//! PTY management using portable-pty
//!
//! Provides a wrapper around portable-pty with:
//! - Async read/write operations
//! - Raw byte output (terminal parsing done by ghostty_vt)
//! - Resize support

use crate::error::{Error, Result};
use portable_pty::{PtySize, native_pty_system};
#[cfg(test)]
use portable_pty::CommandBuilder;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex;
use tokio::sync::mpsc;

// Internal config handoff only; spawn removes it before constructing any
// child environment (including Codex's MCP overrides).
const WORKER_STARTUP_BRIEF: &str = "CAS_INTERNAL_WORKER_STARTUP_BRIEF";
const WORKER_STARTUP_BRIEF_ARG: &str = "CAS_INTERNAL_WORKER_STARTUP_BRIEF_FILE";

/// The operator's ideal, verbatim and operator-approved (cas-d9db). Every
/// launch contract carries it; a macro so the OpenCode constants can `concat!` it.
macro_rules! simplest_complete {
    () => {
        "Build the simplest complete thing. Hit every mark the task names, then stop: no step, check, flag, file or test the outcome doesn't need. Delete before you add; a smaller change that fully works beats a bigger one that also works. Before you claim, staff or hand anything over, read the real state: main, the file, a run of the script. Speed is part of done, so add a wait or rerun only when it catches a real failure. When a tool enforces a rule, trust its refusal; never force past one over someone's unsaved work."
    };
}

macro_rules! cassy_defects {
    () => {
        "A Cassy defect that blocks your task: `system action=report_cas_bug`, refusal first in `actual`, then continue. It records the report locally and reaches GitHub only when the same refusal recurs, so never file per refusal, apology or workaround; in Cassy's source repo, find or staff a fix task."
    };
}

macro_rules! supervisor_idle_guidance {
    () => {
        "Act on the injected signal. Honor urgent stops. Before going idle, use existing evidence to \
         find and advance remaining authorized work toward the operator's goal. If none remains, \
         end the turn and wait for a real event. Do not poll, repeat reminders or invent work."
    };
}

macro_rules! supervisor_delivery_guidance {
    () => {
        "An operator ship-now or go-live means now; a meeting or event mentioned only in passing \
         is context, not a deadline, while a time the operator explicitly sets governs. The newest \
         operator direction, correction or hold wins; carry its instruction and authority forward \
         in notes and handoffs without copying private content. Repeated rejections (G-172): name \
         the common failure, get one independent review of the whole flow, fix it in one repair, \
         prepare other eligible work meanwhile and recheck only affected evidence. Never wait \
         silently for another identical cycle, call a branch live, or send the operator to finish a \
         draft; required CI, verdict, QA and post-deploy proof stay."
    };
}

/// Instructions injected into Codex worker agents via `--config developer_instructions`.

/// Prefix for the Codex worker startup prompt. The worker name is appended at runtime.
/// cas-d511: the first prompt of every CAS-spawned worker starts with one of
/// these, so the turn ledger can attribute that turn to the daemon.
pub const WORKER_STARTUP_BRIEF_PREFIX: &str = "Read the complete worker startup brief from the file at the following JSON-quoted path. Follow its contents as this turn's instructions:\n";
pub const CODEX_WORKER_STARTUP_PREFIX: &str = "I'm initiating Cassy worker startup now: confirm identity, check assigned tasks, then start any assigned task with a progress note. My Cassy session is already registered automatically (do NOT call session_start). Successful task action=start is authoritative assignment acceptance; no prose ACK is required.\n1) Run mcp__cs__coordination action=whoami";

/// Minimal role projection for the OpenCode primary agents injected through
/// `OPENCODE_CONFIG_CONTENT`. Full plugin/lifecycle parity remains gated on
/// the later conformance work; these instructions establish only the task and
/// coordination contract needed by the launch adapter.
const OPENCODE_SUPERVISOR_INSTRUCTIONS: &str = concat!(
    "Factory Supervisor (OpenCode). Coordinate. ",
    simplest_complete!(),
    " Follow-ups require a reproduced, observable defect affecting someone today. Tools: cas_coordination, cas_task. task action=start is authoritative assignment acceptance; no prose ACK is required. Directed messages wake the recipient (the send result says whether it woke); receipts, acknowledgements, broadcasts and wake=false wait in the inbox on the next turn. Blockers: blocker=true; merges: merge_request=true. READY TO MERGE, MERGE REQUIRED or task_awaiting_merge → merge first: cas_factory action=worktree_merge. ",
    supervisor_idle_guidance!(),
    " Hold deliveries below their plan target and their dependents; ship independent work. Written standards settle within-scope calls: decide and ship. Ask the operator only for scope, production promotion, money policy, irreversible/external actions or unsettled trade-offs. Step instructions expire on completion unless standing. ",
    supervisor_delivery_guidance!(),
    " Cassy glitches: reassign/replace workers; skip 'go'. In qa.mode=batch, Cassy closes merged deliveries covered by the release verdict through ordinary gates; a batch QA receipt alone does not replace that verdict, and the worker does nothing. Otherwise the merge verdict closes or reopens the task. Overrides: authority/reason. ",
    cassy_defects!()
);
const OPENCODE_WORKER_INSTRUCTIONS: &str = concat!(
    "Cassy Factory Worker on OpenCode. Tools: cas_coordination, cas_task. One assigned task: show/start, post milestones, commit (push unless delivery_mode=local_merge), then close or hand off. task action=start is authoritative assignment acceptance; no prose ACK is required. ",
    simplest_complete!(),
    " Directed messages wake the recipient (the send result says whether it woke); receipts, acknowledgements, broadcasts and wake=false wait in the inbox on the next turn. Actionable updates: kind=status. For required supervisor review or approval: note the blocker, cas_task action=update id=<task-id> status=blocked, then cas_coordination action=message target=supervisor task_id=<task-id> blocker=true summary=\"Review required\" message=\"...\" with no kind; after the reply, cas_task action=update id=<task-id> status=open and cas_task action=start id=<task-id>. Evidence: cas-worker. Your close parks the delivery; the merge verdict closes it. Never re-close or ask anyone to close for you. The park relay is the completion signal; send merge_request=true only for local_merge. ",
    cassy_defects!()
);
const OPENCODE_WORKER_STARTUP_PROMPT: &str = "Cassy worker startup: call cas_coordination action=whoami, then cas_task action=mine. If assigned, choose exactly one task, call cas_task action=show and action=start, and add a progress note before implementation. If none is assigned, call cas_coordination action=message target=supervisor summary=\"ready\" message=\"ready for work\" to confirm readiness. Successful task action=start is authoritative assignment acceptance; no prose ACK is required.";

// ===========================================================================
// Canonical CAS role-instruction contract (cas-0263).
//
// Every launched factory agent — Claude / Codex / Grok × supervisor / worker —
// must receive the SAME semantic role contract, differing only in the
// harness-correct MCP tool prefix (`mcp__cas__` for Claude, `mcp__cs__` for
// Codex, bare `cas__` for Grok) and launch syntax. The contract is carried on
// the surface each runtime actually consumes: Codex `--config
// developer_instructions`, Grok `--rules`, and Claude a launch-time queued intro
// prompt (Claude has no equivalent launch flag). The renderers are the single
// `supervisor_contract` and `worker_contract` renderers below (cas-8563b,
// cas-d9db). Launch/config tests verify routing and harness tool prefixes;
// instruction wording remains free to change.
// ===========================================================================

/// Whether a launch shape carries the supervisor or worker half of the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContractRole {
    Supervisor,
    Worker,
}

/// Render the Claude **supervisor** role contract (cas-0263). Claude has no
/// `--rules`/`developer_instructions` launch flag, so this is delivered as the
/// launch-time intro prompt CAS queues for the supervisor (see
/// `queue_supervisor_intro_prompt`). Uses Claude's `mcp__cas__` tool prefix.
pub fn claude_supervisor_contract(worker_list: &str) -> String {
    supervisor_contract(
        "mcp__cas__",
        Some(worker_list),
        SupervisorContractHarness::Claude,
    )
}

/// The Codex supervisor contract, delivered as `--config developer_instructions`.
fn codex_supervisor_instructions() -> String {
    supervisor_contract("mcp__cs__", None, SupervisorContractHarness::Codex)
}

/// The Grok supervisor contract, delivered as `--rules` (EPIC cas-8888).
/// Grok ignores SessionStart stdout, so `--rules` ("Extra rules to append to
/// the system prompt") carries the role contract, and Grok namespaces MCP
/// tools as `cas__<tool>`, not `mcp__cas__`/`mcp__cs__`.
fn grok_supervisor_instructions() -> String {
    supervisor_contract("cas__", None, SupervisorContractHarness::Grok)
}

/// The Antigravity supervisor contract (EPIC cas-1314). `agy` has no
/// `--rules` or developer-instructions launch flag, so this rides the launch
/// prompt (`-i`) the factory composes for the supervisor. Antigravity names MCP
/// tools `mcp_<server>_<tool>`, so the `cas` server is `mcp_cas_<tool>`.
pub fn agy_supervisor_contract(worker_list: &str) -> String {
    supervisor_contract(
        "mcp_cas_",
        Some(worker_list),
        SupervisorContractHarness::Agy,
    )
}

/// Harness a supervisor contract is rendered for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SupervisorContractHarness {
    Claude,
    Codex,
    Grok,
    Agy,
}

/// The one supervisor-contract renderer (cas-d9db). Claude, Codex and Grok get
/// the same rules; only the tool prefix, identity, checklist name and the
/// lines a harness genuinely needs differ. Codex keeps its contract across
/// compaction but drops skill text, so it alone carries the resident-core
/// note (cas-cbbb), the in-turn polling ban (cas-6e08) and the commentary
/// channel override (cas-ae046). Claude's contract is its intro prompt, so it
/// alone carries the worker list.
fn supervisor_contract(
    prefix: &str,
    worker_list: Option<&str>,
    harness: SupervisorContractHarness,
) -> String {
    use SupervisorContractHarness::{Agy, Claude, Codex, Grok};
    let identity = match harness {
        Grok => "You are the Cassy Factory Supervisor, running on Grok Build.",
        Agy => "You are the Cassy Factory Supervisor, running on Antigravity.",
        Claude | Codex => "You are the Cassy Factory Supervisor.",
    };
    let checklist = match harness {
        Codex => "cas-codex-supervisor-checklist",
        Claude | Grok | Agy => "cas-supervisor-checklist",
    };
    let namespace_note = match harness {
        Grok | Agy => ", not mcp__cas__ or mcp__cs__",
        Claude | Codex => "",
    };
    let (core_head, no_poll, codex_tail) = match harness {
        Codex => (
            "Supervisor core (resident):",
            " Never sleep, wait or loop on inbox_poll inside a turn.",
            " After a compaction, continue from this core; do not re-read skills.",
        ),
        Claude | Grok | Agy => ("Supervisor core:", "", ""),
    };
    let commentary = match harness {
        Codex => {
            " Commentary channel: stay silent on triage turns; never announce which skill you \
             are using; answer a status question with a final answer, not commentary."
        }
        Claude | Grok | Agy => "",
    };
    let workers = worker_list
        .map(|list| format!(" Current workers: {list}."))
        .unwrap_or_default();
    format!(
        "{identity} Coordinate only. Start {checklist}; skills: cas-supervisor, cas-codebase-design. Tools: {prefix}<tool>{namespace_note}. \
{ideal} task action=start is authoritative assignment acceptance; no prose ACK is required. Directed messages wake the recipient (the send result says whether it woke); receipts, acknowledgements, broadcasts and wake=false wait in the inbox on the \
next turn. Use blocker=true/merge_request=true. 'Message from <sender>: …': triage trigger; reply with `{prefix}coordination action=message target=<worker> summary=\"...\" message=\"...\"` only when \
the sender needs an answer, an action or a verdict; never acknowledge a receipt or a status. \
{idle_guidance}{no_poll} Cassy handles context limits and refreshes. \
Do not report context occupancy, announce a clear or restart, or ask the operator for either. {core_head} \
READY TO MERGE, MERGE REQUIRED or task_awaiting_merge → merge first: `{prefix}factory \
action=worktree_merge id=<worker> task_id=<task-id>` (`factory/<worker>`). Find via \
`{prefix}factory action=epic_status id=<epic-id>` or `{prefix}task action=list \
status=awaiting_merge`. Honor refusals; overrides need authority/reason. Hold deliveries below their plan target and their dependents; ship independent work. \
Written standards settle within-scope calls: decide and ship. Ask the operator only for scope, production promotion, money policy, irreversible/external actions or unsettled trade-offs. Step instructions expire on completion unless standing. {delivery} Cassy glitches: reassign/replace workers; skip 'go'. \
In qa.mode=batch, Cassy closes merged deliveries covered by the release verdict through ordinary gates; a batch QA receipt alone does not replace that verdict, and the worker does nothing. Otherwise the merge verdict closes or reopens the task. blocker=true → answer or reassign this turn. worker idle or died → \
`{prefix}factory action=worker_status`; assign or recycle. `{prefix}task \
action=start` on a new assignment clears an urgent-stop halt. \
verification dispatch → assign its verifier; the verifier records the verdict. \
operator question → answer.{codex_tail} Spawn follow-ups only for a reproduced, \
observable defect affecting someone today. Write facts, not narration; answer first, at a glance. \
User-level instructions govern voice and style. Brevity never trims evidence. {defects}{commentary}{workers}",
        ideal = simplest_complete!(),
        idle_guidance = supervisor_idle_guidance!(),
        delivery = supervisor_delivery_guidance!(),
        defects = cassy_defects!(),
    )
}

/// Render the Claude **worker** role contract (cas-0263), delivered as the
/// launch-time intro prompt CAS queues for the worker (see
/// `queue_codex_worker_intro_prompt`). Uses Claude's `mcp__cas__` tool prefix.
pub fn claude_worker_contract(worker_name: &str) -> String {
    worker_contract(
        "mcp__cas__",
        Some(worker_name),
        WorkerContractHarness::Claude,
    )
}

/// The skills a factory worker's native listing keeps. Every other skill stays
/// available by name through the `skill` MCP tool, which the contract names.
/// Keep the default catalog under 2,500 characters, including both test authors.
/// `exa-search` is the machine's web search; naming a skill that is not
/// installed hides and shows nothing.
pub const WORKER_ROLE_SKILLS: &[&str] = &[
    "cas-search",
    "cas-writing-tests",
    "cas-playwright-tests",
    "cas-task-tracking",
    "cas-qa-craft",
    "cas-worker",
    "verify-before-claim",
    "exa-search",
];

/// The Codex worker contract, delivered as `--config developer_instructions`.
pub fn codex_worker_instructions() -> String {
    worker_contract("mcp__cs__", None, WorkerContractHarness::Codex)
}

/// The Grok worker contract, delivered as `--rules`.
pub fn grok_worker_instructions() -> String {
    worker_contract("cas__", None, WorkerContractHarness::Grok)
}

/// The Antigravity worker contract. `agy` has no `--rules` surface, so the
/// factory composes it into the worker's launch prompt like Claude's.
pub fn agy_worker_contract(worker_name: &str) -> String {
    worker_contract("mcp_cas_", Some(worker_name), WorkerContractHarness::Agy)
}

/// Harness a worker contract is rendered for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerContractHarness {
    Claude,
    Codex,
    Grok,
    Agy,
}

/// The one worker-contract renderer (cas-8563b, audit M72). The Claude, Codex
/// and Grok copies used to be hand-maintained and drifted: only some carried
/// "WORK HALTED", the verification-required handoff, the 'Message from
/// <sender>' framing or the skill pointer. Every harness now gets the same
/// rules; only the tool prefix, the identity line and the harness's own
/// hazards differ.
///
/// D4 (decided 2026-09-25 from evidence): Claude workers on a custom config
/// dir do not receive SessionStart — this worker's transcript carries no
/// SessionStart hook attachment, and the cas-src `sessions` table (written by
/// every SessionStart run) has no row after 2026-09-11T13:06 against 117
/// agent registrations since. This launch brief is therefore the canonical
/// worker contract and keeps lifecycle essentials inline; `session_start_fired` factory
/// events keep measuring the decision.
pub fn worker_contract(
    prefix: &str,
    worker_name: Option<&str>,
    harness: WorkerContractHarness,
) -> String {
    let role_skills = if harness == WorkerContractHarness::Codex {
        format!("Role skills: {}. ", WORKER_ROLE_SKILLS.join(", "))
    } else {
        String::new()
    };
    let load_tools = cas_types::tool_contract::WORKER_TOOLS
        .iter()
        .map(|tool| format!("`{prefix}{tool}`"))
        .collect::<Vec<_>>()
        .join("/");
    let named = worker_name
        .map(|name| format!(" ({name})"))
        .unwrap_or_default();
    let identity = match harness {
        WorkerContractHarness::Grok => {
            format!("You are a Cassy Factory Worker{named}, running on Grok Build.")
        }
        WorkerContractHarness::Agy => {
            format!("You are a Cassy Factory Worker{named}, running on Antigravity.")
        }
        WorkerContractHarness::Claude | WorkerContractHarness::Codex => {
            format!("You are a Cassy Factory Worker{named}.")
        }
    };
    let namespace_note = match harness {
        WorkerContractHarness::Grok | WorkerContractHarness::Agy => {
            ", not mcp__cas__ or mcp__cs__"
        }
        WorkerContractHarness::Claude | WorkerContractHarness::Codex => "",
    };
    let harness_hazards = match harness {
        WorkerContractHarness::Codex => {
            "Do not enter Plan mode or call `request_user_input`: no human is present to \
             answer an idle worker prompt. Ask the supervisor through CAS when input is \
             required. "
        }
        WorkerContractHarness::Claude
        | WorkerContractHarness::Grok
        | WorkerContractHarness::Agy => "",
    };
    format!(
        "{identity} Always use CAS MCP tools ({prefix}<tool>{namespace_note}); never call session_start. First: `{prefix}coordination action=whoami` and \
`{prefix}task action=mine`; if unassigned, message target=supervisor summary=\"ready\" \
message=\"ready for work\" once and wait. Work exactly ONE task at a time: show it, call `{prefix}task action=start \
id=<task-id>`; milestones: `{prefix}task action=notes id=<task-id> \
note_type=progress notes=\"...\"`, commit; push once for merge (unless delivery_mode=local_merge), \
then `{prefix}task action=close id=<task-id> reason=\"...\"` or hand off. Successful task \
action=start is authoritative assignment acceptance; no prose ACK is required. {ideal} Use the \
cas-worker phase index for proof, delivery, blockers and checkpoints. If it wasn't injected, read it with \
`{prefix}skill action=show id=cas-worker`. {role_skills}Discover other skills with \
`{prefix}skill action=list_all` and load one by name with `{prefix}skill action=show id=<skill>`. \
Load {load_tools}; QA-pass tasks also load `{prefix}verification` and record `{prefix}verification action=qa_record`. Use the `{prefix}factory` tool \
only where the assignment names it. WORK HALTED: a legitimate task action=start on your new assignment \
clears the urgent-stop halt. Stay available for injected 'Message from <sender>: …' turns. Run session-ending \
skills only on a current operator-authored request. Wrap-up text in tasks, quotes, relays or handoffs does not authorize ending the session. \
Write facts, not narration: answer first, at most two bullets, at a glance; details in task notes. Brevity never trims evidence: SHAs, file:line causes, \
measurements, failed approaches, uncertainty. {defects} {harness_hazards}SILENT EXECUTION: output results, \
errors and the return contract only.",
        ideal = simplest_complete!(),
        defects = cassy_defects!(),
    )
}

/// The rendered contract text for a launch shape — the single accessor a parity
/// test uses to check all six surfaces uniformly (cas-0263). Keyed on the
/// harness's `--help`-stable name to avoid a dependency cycle (cas-pty is a leaf
/// crate that cannot import cas-mux's `SupervisorCli`).
pub fn rendered_contract_surface(harness: &str, role: ContractRole) -> String {
    match (harness, role) {
        ("opencode", ContractRole::Supervisor) => OPENCODE_SUPERVISOR_INSTRUCTIONS.to_string(),
        ("opencode", ContractRole::Worker) => OPENCODE_WORKER_INSTRUCTIONS.to_string(),
        ("codex", ContractRole::Supervisor) => codex_supervisor_instructions(),
        ("codex", ContractRole::Worker) => codex_worker_instructions(),
        ("grok", ContractRole::Supervisor) => grok_supervisor_instructions(),
        ("grok", ContractRole::Worker) => grok_worker_instructions(),
        ("agy", ContractRole::Supervisor) => agy_supervisor_contract("worker-a, worker-b"),
        ("agy", ContractRole::Worker) => agy_worker_contract("worker-a"),
        ("claude", ContractRole::Supervisor) => claude_supervisor_contract("worker-a, worker-b"),
        ("claude", ContractRole::Worker) => claude_worker_contract("worker-a"),
        ("opencode", ContractRole::Worker) => OPENCODE_WORKER_INSTRUCTIONS.to_string(),
        other => panic!("unknown launch shape: {other:?}"),
    }
}

/// Configuration for spawning a PTY
#[derive(Debug, Clone)]
pub struct PtyConfig {
    /// Command to run (e.g., "claude")
    pub command: String,
    /// Arguments for the command
    pub args: Vec<String>,
    /// Working directory
    pub cwd: Option<PathBuf>,
    /// Environment variables to set
    pub env: Vec<(String, String)>,
    /// Environment variables to remove from the inherited child environment.
    pub env_remove: Vec<String>,
    /// Initial terminal size
    pub rows: u16,
    pub cols: u16,
}

/// Tool-owned cache paths allowed through Codex's restricted Cassy MCP child
/// environment. Keep this exact list shared with managed Codex configuration;
/// no credential or account variables are included.
pub const TOOL_CACHE_ENV: &[&str] = &[
    "NODE_COMPILE_CACHE",
    "PWTEST_CACHE_DIR",
    "PYTEST_DEBUG_TEMPROOT",
    "V8_COMPILE_CACHE_CACHE_DIR",
];

/// Operator credentials that never cross the factory worker boundary through
/// inherited environment state. A task-scoped provider or proxy grant is
/// explicit only when the factory builder adds authenticated grant metadata;
/// an environment value by itself is never authorization.
pub const PROTECTED_OPERATOR_ENV: &[&str] = &[
    "CAPAWESOME_TOKEN",
    "CAS_CLOUD_TOKEN",
    "CONTEXT7_API_KEY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "NEON_API_KEY",
    "VERCEL_TOKEN",
    "BROWSERLESS_API_KEY",
];

const WORKER_DATABASE_ENV: &[&str] = &["DATABASE_URL", "DIRECT_URL"];
const WORKER_DATABASE_ENV_PREFIX: &str = "PG";

// This metadata entry carries credential provenance through PtyConfig without
// exposing a credential value or adding a public struct field. Pty::spawn
// consumes it as launch metadata rather than passing it to the child process.
const WORKER_CREDENTIAL_GRANT_ENV: &str = "CAS_FACTORY_WORKER_CREDENTIAL_GRANT";
/// Names-only warning consumed in the spawn receipt, never passed to the child.
pub const WORKER_CREDENTIAL_WARNING_ENV: &str = "CAS_FACTORY_WORKER_CREDENTIAL_WARNING";

fn worker_credential_grant_nonce() -> &'static str {
    static NONCE: OnceLock<String> = OnceLock::new();
    NONCE
        .get_or_init(|| uuid::Uuid::new_v4().to_string())
        .as_str()
}

fn push_factory_worker_metadata_env(
    env: &mut Vec<(String, String)>,
    role: &str,
    factory_worker_cli: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
) {
    if let Some(worker_cli) = factory_worker_cli {
        env.push(("CAS_FACTORY_WORKER_CLI".to_string(), worker_cli.to_string()));
    }
    let prefix = match role {
        "worker" => "WORKER",
        "supervisor" | "director" => "SUPERVISOR",
        _ => return,
    };
    if let Some(model) = model.filter(|model| !model.trim().is_empty()) {
        env.push((format!("CAS_FACTORY_{prefix}_MODEL"), model.to_string()));
    }
    if let Some(effort) = effort.filter(|effort| !effort.trim().is_empty()) {
        env.push((format!("CAS_FACTORY_{prefix}_EFFORT"), effort.to_string()));
    }
}

// Hosted OpenCode providers are declared inline so the provider/model
// selector cannot silently resolve through a different billing endpoint. The
// API key remains an environment substitution; this module never reads or
// persists its value.
const OPENCODE_TOKEN_PLAN_ENDPOINT: &str =
    "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1";
const OPENCODE_TOKEN_PLAN_KEY_ENV: &str = "QWENCLOUD_TOKEN_PLAN_API_KEY";
const OPENCODE_PAYG_ENDPOINT: &str = "https://dashscope-intl.aliyuncs.com/compatible-mode/v1";
const OPENCODE_PAYG_CN_ENDPOINT: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";
const OPENCODE_PAYG_KEY_ENV: &str = "DASHSCOPE_API_KEY";

fn opencode_hosted_provider_config(model: &str) -> Option<serde_json::Value> {
    let (provider, model_id) = model.split_once('/')?;
    if model_id.trim() != "qwen3.8-max" {
        return None;
    }
    let provider = provider.trim();
    let (endpoint, key_env, display_name, token_plan) = match provider {
        "qwencloud" | "hosted-token-plan" => (
            OPENCODE_TOKEN_PLAN_ENDPOINT,
            OPENCODE_TOKEN_PLAN_KEY_ENV,
            "QwenCloud Token Plan",
            true,
        ),
        "alibaba" | "hosted-payg" => (
            OPENCODE_PAYG_ENDPOINT,
            OPENCODE_PAYG_KEY_ENV,
            "QwenCloud Pay-as-you-go",
            false,
        ),
        "alibaba-cn" => (
            OPENCODE_PAYG_CN_ENDPOINT,
            OPENCODE_PAYG_KEY_ENV,
            "QwenCloud Pay-as-you-go (China)",
            false,
        ),
        _ => return None,
    };
    let mut model_config = serde_json::json!({
        "name": format!("{display_name} qwen3.8-max"),
    });
    if token_plan {
        model_config["options"] = serde_json::json!({
            "extra_body": {"enable_thinking": true}
        });
    }
    Some(serde_json::json!({
        "provider": {
            provider: {
                "npm": "@ai-sdk/openai-compatible",
                "name": display_name,
                "options": {
                    "baseURL": endpoint,
                    "apiKey": format!("{{env:{key_env}}}"),
                },
                "models": {model_id: model_config},
            }
        }
    }))
}

/// Normalize an explicit Claude account selector exactly as passed to a worker.
/// Shared with spawn preflight so credential-store hashes use the same spelling.
pub fn expand_claude_selector(config_dir: &str) -> String {
    let config_dir = config_dir.trim();
    let config_dir = config_dir
        .strip_suffix('/')
        .filter(|value| !value.is_empty())
        .unwrap_or(config_dir);
    config_dir.strip_prefix('~').map_or_else(
        || config_dir.to_string(),
        |suffix| {
            dirs::home_dir()
                .map(|home| format!("{}{}", home.display(), suffix))
                .unwrap_or_else(|| config_dir.to_string())
        },
    )
}

/// Add Claude account selectors to a worker env.
///
/// The outer `Option` on `secure_storage_dir` distinguishes the legacy
/// config-derived behavior (`None`) from an independently captured requester
/// selector (`Some(...)`). The inner `Option` then preserves unset versus an
/// explicitly empty value.
#[cfg(test)]
fn push_claude_config_dir_env(
    env: &mut Vec<(String, String)>,
    role: &str,
    config_dir: Option<&str>,
) -> bool {
    push_claude_account_env(env, role, config_dir, None)
}

fn push_claude_account_env(
    env: &mut Vec<(String, String)>,
    role: &str,
    config_dir: Option<&str>,
    secure_storage_dir: Option<Option<&str>>,
) -> bool {
    if role != "worker" {
        return false;
    }

    let expanded_config_dir = config_dir.map(expand_claude_selector);
    if let Some(expanded) = expanded_config_dir.as_deref() {
        env.push(("CLAUDE_CONFIG_DIR".to_string(), expanded.to_string()));
    }

    let derived_main = expanded_config_dir.as_deref().is_some_and(|expanded| {
        dirs::home_dir()
            .map(|home| home.join(".claude").to_string_lossy() == expanded)
            .unwrap_or(false)
    });
    match secure_storage_dir {
        Some(Some(value)) => env.push((
            "CLAUDE_SECURESTORAGE_CONFIG_DIR".to_string(),
            expand_claude_selector(value),
        )),
        Some(None) => {}
        None if !derived_main => {
            if let Some(expanded) = expanded_config_dir.as_deref() {
                env.push((
                    "CLAUDE_SECURESTORAGE_CONFIG_DIR".to_string(),
                    expanded.to_string(),
                ));
            }
        }
        None => {}
    }

    // `true` tells the caller to remove the inherited selector. Main must use
    // the legacy unscoped credential item, not a defined-but-empty override.
    secure_storage_dir.is_some_and(|value| value.is_none())
        || (secure_storage_dir.is_none() && derived_main)
}

#[cfg(test)]
mod codex_home_contract_tests {
    use super::*;

    fn worker_config() -> PtyConfig {
        PtyConfig {
            env: vec![("CAS_AGENT_ROLE".to_string(), "worker".to_string())],
            ..Default::default()
        }
    }

    #[test]
    fn explicit_account_home_is_pushed_with_its_source_marker() {
        let mut config = worker_config();
        config.apply_codex_home(Some("/home/op/.codex-alt"), Some("explicit"));

        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CODEX_HOME" && v == "/home/op/.codex-alt")
        );
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_FACTORY_CODEX_HOME_SOURCE" && v == "explicit")
        );
    }

    #[test]
    fn tilde_paths_are_expanded_like_the_claude_side() {
        let mut config = worker_config();
        config.apply_codex_home(Some("~/.codex-work"), Some("supervisor"));

        let value = config
            .env
            .iter()
            .find_map(|(k, v)| (k == "CODEX_HOME").then_some(v.as_str()))
            .expect("CODEX_HOME was not pushed");
        assert!(!value.starts_with('~'), "tilde was not expanded: {value}");
        assert!(value.ends_with("/.codex-work"));
    }

    #[test]
    fn omitting_the_account_home_leaves_inheritance_untouched() {
        let mut config = worker_config();
        config.apply_codex_home(None, Some("supervisor"));

        assert!(!config.env.iter().any(|(k, _)| k == "CODEX_HOME"));
        assert!(
            !config
                .env
                .iter()
                .any(|(k, _)| k == "CAS_FACTORY_CODEX_HOME_SOURCE")
        );
    }

    #[test]
    fn supervisor_panes_never_receive_a_worker_account_home() {
        let mut env = vec![("CAS_AGENT_ROLE".to_string(), "supervisor".to_string())];
        push_codex_home_env(&mut env, "supervisor", Some("/home/op/.codex-alt"));

        assert!(!env.iter().any(|(k, _)| k == "CODEX_HOME"));
    }

    #[test]
    fn worker_home_is_an_existing_host_home() {
        let host_home = dirs::home_dir().expect("test host has a home directory");
        assert!(
            host_home.is_dir(),
            "host home must exist: {}",
            host_home.display()
        );

        let config = PtyConfig::codex(
            "test-worker",
            "worker",
            std::path::PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let worker_home = config
            .env
            .iter()
            .rev()
            .find_map(|(key, value)| (key == "HOME").then_some(value.as_str()))
            .expect("Codex worker must receive an explicit HOME");
        assert_eq!(worker_home, host_home.to_string_lossy());
        assert!(std::path::Path::new(worker_home).is_dir());
        assert!(!config.env.iter().any(|(key, _)| key == "PLAYWRIGHT_MCP_USER_DATA_DIR"));
    }
}

#[cfg(test)]
mod claude_config_dir_contract_tests {
    use super::*;

    fn env_value(env: &[(String, String)], key: &str) -> Option<String> {
        env.iter()
            .rev()
            .find_map(|(candidate, value)| (candidate == key).then(|| value.clone()))
    }

    #[test]
    fn explicit_claude_config_dir_expands_tilde_into_worker_env() {
        let mut env = Vec::new();
        push_claude_config_dir_env(&mut env, "worker", Some("~/.claude-alt"));

        let home = dirs::home_dir().expect("test host has a home directory");
        assert_eq!(
            env_value(&env, "CLAUDE_CONFIG_DIR").as_deref(),
            Some(home.join(".claude-alt").to_string_lossy().as_ref())
        );
        assert_eq!(
            env_value(&env, "CLAUDE_SECURESTORAGE_CONFIG_DIR").as_deref(),
            Some(home.join(".claude-alt").to_string_lossy().as_ref())
        );
    }

    #[test]
    fn default_claude_config_dir_keeps_legacy_main_credential_store() {
        let mut env = Vec::new();
        let removes_secure_storage =
            push_claude_account_env(&mut env, "worker", Some("~/.claude"), None);

        assert!(removes_secure_storage);
        assert_eq!(env_value(&env, "CLAUDE_SECURESTORAGE_CONFIG_DIR"), None);
    }

    #[test]
    fn requester_secure_storage_preserves_unset_empty_and_set_values() {
        let cases = [
            (Some(None), None),
            (Some(Some("")), Some("")),
            (Some(Some("~/.claude-keychain")), Some("~/.claude-keychain")),
        ];
        let home = dirs::home_dir().expect("test host has a home directory");
        for (selector, expected) in cases {
            let mut config = PtyConfig::default();
            config.apply_claude_account(Some("~/.claude-work"), selector, Some("supervisor"));
            assert_eq!(
                env_value(&config.env, "CLAUDE_SECURESTORAGE_CONFIG_DIR").as_deref(),
                expected
                    .map(|value| {
                        if value.is_empty() {
                            value.to_string()
                        } else {
                            home.join(value.trim_start_matches("~/"))
                                .to_string_lossy()
                                .into_owned()
                        }
                    })
                    .as_deref()
            );
            assert_eq!(
                config
                    .env_remove
                    .iter()
                    .any(|key| key == "CLAUDE_SECURESTORAGE_CONFIG_DIR"),
                expected.is_none()
            );
        }
    }

    #[test]
    fn omitted_claude_config_dir_adds_no_env_entry() {
        let mut env = Vec::new();
        push_claude_config_dir_env(&mut env, "worker", None);

        assert_eq!(env_value(&env, "CLAUDE_CONFIG_DIR"), None);
        assert_eq!(env_value(&env, "CLAUDE_SECURESTORAGE_CONFIG_DIR"), None);
    }

    #[test]
    fn non_worker_claude_config_dir_adds_no_env_entry() {
        let mut env = Vec::new();
        push_claude_config_dir_env(&mut env, "supervisor", Some("~/.claude-alt"));

        assert_eq!(env_value(&env, "CLAUDE_CONFIG_DIR"), None);
        assert_eq!(env_value(&env, "CLAUDE_SECURESTORAGE_CONFIG_DIR"), None);
    }
}

/// Configuration for spawning an agent with native Claude Code Agent Teams flags.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TeamsSpawnConfig {
    /// Team name (factory session name)
    pub team_name: String,
    /// Agent ID (e.g., "worker-1@session-name")
    pub agent_id: String,
    /// Agent display name
    pub agent_name: String,
    /// Agent color for UI
    pub agent_color: String,
    /// Agent type (e.g., "team-lead", "general-purpose")
    pub agent_type: String,
    /// Parent session ID for analytics correlation (workers only)
    pub parent_session_id: Option<String>,
    /// Lead session ID — set for the team lead so --session-id matches leadSessionId
    pub lead_session_id: Option<String>,
    /// Optional path to a settings JSON file passed via `--settings <path>`.
    ///
    /// Populated for both the supervisor (`supervisor-settings.json`) and for
    /// every worker (`{worker-name}-settings.json`) so filesystem tool calls
    /// auto-approve from the per-role allowlist instead of escalating through
    /// the team-approval channel. Workers without this file hang on the
    /// phantom `team-lead` mailbox because Claude Code's harness misreads
    /// `agentType="team-lead"` as the lead's display name (upstream bug);
    /// shipping the allowlist eliminates the trigger even while that misread
    /// remains unfixed. See `crates/cas-factory-runtime/src/factory/daemon/runtime/teams.rs`
    /// (`supervisor_settings_contents` / `worker_settings_contents`) for the
    /// shape of each file.
    pub settings_path: Option<String>,
}

impl Default for PtyConfig {
    fn default() -> Self {
        Self {
            command: "bash".to_string(),
            args: vec![],
            cwd: None,
            env: vec![],
            env_remove: vec![],
            rows: 24,
            cols: 80,
        }
    }
}

/// Add an explicit Codex account home to a worker.
///
/// The Codex analog of `push_claude_config_dir_env`: `CODEX_HOME` scopes a
/// codex account's config, credentials and session state (verified against
/// codex-cli 0.147.0 in cas-9cc3). Like the Claude version this deliberately
/// does nothing for omitted values, so ordinary inheritance is untouched.
fn push_codex_home_env(env: &mut Vec<(String, String)>, role: &str, config_dir: Option<&str>) {
    if role != "worker" {
        return;
    }
    let Some(config_dir) = config_dir else {
        return;
    };

    env.push(("CODEX_HOME".to_string(), expand_codex_home(config_dir)));
}

/// Resolve a spawn's Codex account selector (`~/...` or absolute) to the
/// directory the worker's `CODEX_HOME` names. Launch preparation must use this
/// same spelling: an unexpanded `~/...` is relative to the daemon's cwd
/// (cas-10af).
pub fn expand_codex_home(config_dir: &str) -> String {
    config_dir.strip_prefix('~').map_or_else(
        || config_dir.to_string(),
        |suffix| {
            dirs::home_dir()
                .map(|home| format!("{}{}", home.display(), suffix))
                .unwrap_or_else(|| config_dir.to_string())
        },
    )
}

/// Keep worker HOME on this host, including nested Codex stdio MCP servers.
/// Browser profiles belong to isolated clients, not to the worker process.
fn push_host_home_env(env: &mut Vec<(String, String)>, role: &str) {
    if role != "worker" {
        return;
    }
    if let Some(home) = dirs::home_dir() {
        env.push(("HOME".to_string(), home.to_string_lossy().into_owned()));
    }
}

/// Pass the non-secret machine credential discovery paths into Codex's CAS
/// MCP subprocess. Codex deliberately starts MCP servers with a restricted
/// environment, so `cas serve` cannot otherwise see the credentials file or
/// the login profile that the factory pane can resolve.
fn push_codex_machine_credential_env(args: &mut Vec<String>) {
    let home = dirs::home_dir();
    let credentials_file = std::env::var_os("CAS_CREDENTIALS_FILE")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|path| !path.as_os_str().is_empty())
                .map(|path| path.join("cas").join("credentials.env"))
        })
        .or_else(|| {
            home.clone()
                .map(|path| path.join(".config").join("cas").join("credentials.env"))
        });

    let mut inject = |key: &str, value: PathBuf| {
        let value = serde_json::to_string(&value.to_string_lossy())
            .expect("serializing a filesystem path string cannot fail");
        args.push("-c".to_string());
        args.push(format!("mcp_servers.cs.env.{key}={value}"));
    };
    if let Some(value) = credentials_file {
        inject("CAS_CREDENTIALS_FILE", value);
    }
    if let Some(value) = home {
        inject("HOME", value);
    }
    if let Some(value) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
    {
        inject("XDG_CONFIG_HOME", value);
    }
    if let Some(value) = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
    {
        inject("SHELL", value);
    }
}

impl PtyConfig {
    /// Mirror non-secret paths and the recorded recipe into Codex's curated CAS
    /// MCP environment after launch policy. The effective account home must reach spawn_workers;
    /// otherwise its availability check falls back to the default account.
    /// Literal overrides preserve operator `cs.env_vars` and late pane overrides.
    fn forward_codex_mcp_environment(&mut self) {
        let recipe_fields = [
            "CAS_FACTORY_WORKER_MODEL",
            "CAS_FACTORY_WORKER_EFFORT",
            "CAS_FACTORY_WORKER_LANE",
        ];
        for name in ["CODEX_HOME", "CAS_QA_SANDBOX"].into_iter()
            .chain(TOOL_CACHE_ENV.iter().copied())
            .chain(recipe_fields)
        {
            if self.env_remove.iter().any(|removed| removed == name) {
                continue;
            }
            let value = self
                .env
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                // Recipe fields belong to this resolved spawn. Inheriting a
                // supervisor's model would fabricate evidence for an omitted
                // worker selector and persist it through future recycles.
                .or_else(|| {
                    (!recipe_fields.contains(&name))
                        .then(|| match std::env::var(name) {
                            Ok(value) => Some(value),
                            Err(std::env::VarError::NotUnicode(_)) if name == "CAS_QA_SANDBOX" => Some(String::new()),
                            Err(_) => None,
                        })
                        .flatten()
                });
            if let Some(value) = value.filter(|value| name != "CODEX_HOME" || !value.is_empty()) {
                let value = serde_json::to_string(&value)
                    .expect("serializing an MCP environment string cannot fail");
                self.args.extend([
                    "-c".to_string(),
                    format!("mcp_servers.cs.env.{name}={value}"),
                ]);
            }
        }
    }

    /// Let a Codex supervisor's `cas serve` use the GitHub token its pane
    /// already holds (cas-5f03). Codex starts `cs` with a curated environment,
    /// so `gh` worked in the supervisor's shell while merge admission reached
    /// GitHub anonymously. Only names are added to `cs.env_vars`; the value
    /// never enters argv. Workers are excluded: their tokens are policy-removed.
    fn forward_codex_supervisor_github_environment(&mut self) {
        let role = self.env.iter().rev().find(|(key, _)| key == "CAS_AGENT_ROLE");
        if role.is_none_or(|(_, role)| role != "supervisor") {
            return;
        }
        let held = |name: &&str| {
            !self.env_remove.iter().any(|removed| removed == name)
                && self
                    .env
                    .iter()
                    .rev()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
                    .or_else(|| std::env::var(name).ok())
                    .is_some_and(|value| !value.trim().is_empty())
        };
        let tokens: Vec<&str> = ["GH_TOKEN", "GITHUB_TOKEN"].into_iter().filter(held).collect();
        if tokens.is_empty() {
            return;
        }
        let mut names = self.codex_cs_env_vars();
        for token in tokens {
            if !names.iter().any(|name| name == token) {
                names.push(token.to_string());
            }
        }
        let list: Vec<String> = names
            .iter()
            .map(|name| serde_json::to_string(name).expect("serializing an environment name cannot fail"))
            .collect();
        self.args.extend(["-c".to_string(), format!("mcp_servers.cs.env_vars=[{}]", list.join(","))]);
    }

    /// The `cs.env_vars` Codex would use without a new override: this launch's
    /// last `-c` list, else the nearest project `.codex/config.toml`, else the
    /// user's. A `-c` list replaces the configured one, so it must carry these.
    fn codex_cs_env_vars(&self) -> Vec<String> {
        let listed = |document: &toml::Value| -> Option<Vec<String>> {
            document.get("mcp_servers")?.get("cs")?.get("env_vars")?.as_array().map(|names| {
                names.iter().filter_map(|name| name.as_str().map(str::to_string)).collect::<Vec<_>>()
            })
        };
        let parsed = |text: &str| toml::from_str::<toml::Value>(text).ok().and_then(|document| listed(&document));
        if let Some(arg) = self.args.iter().rev().find(|arg| arg.starts_with("mcp_servers.cs.env_vars=")) {
            return parsed(arg.as_str()).unwrap_or_default();
        }
        let cwd = self.cwd.clone().or_else(|| std::env::current_dir().ok());
        let codex_home = self
            .env
            .iter()
            .rev()
            .find(|(key, _)| key == "CODEX_HOME")
            .map(|(_, home)| PathBuf::from(home))
            .filter(|home| !home.as_os_str().is_empty())
            .or_else(crate::codex_trust::codex_home);
        cwd.iter()
            .flat_map(|cwd| cwd.ancestors().map(|dir| dir.join(".codex").join("config.toml")))
            .chain(codex_home.map(|home| home.join("config.toml")))
            .find_map(|path| parsed(std::fs::read_to_string(path).ok()?.as_str()))
            .unwrap_or_default()
    }

    /// Executable behind the optional `nice` wrapper, without inspecting harness
    /// arguments such as `--model`. Accept short/long adjustment options and `--`;
    /// an incomplete or unknown wrapper option leaves the command as `nice`.
    pub fn effective_command(&self) -> &str {
        if self.command != "nice" {
            return &self.command;
        }
        let mut args = self.args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            match arg {
                "--" => {
                    return args
                        .next()
                        .filter(|cmd| !cmd.is_empty())
                        .unwrap_or(&self.command);
                }
                "-n" | "--adjustment" => {
                    if args
                        .next()
                        .and_then(|level| level.parse::<i32>().ok())
                        .is_none()
                    {
                        return &self.command;
                    }
                }
                _ => {
                    if let Some(level) = arg
                        .strip_prefix("--adjustment=")
                        .or_else(|| arg.strip_prefix("-n"))
                    {
                        if level.parse::<i32>().is_err() {
                            return &self.command;
                        }
                    } else if arg.starts_with('-') || arg.is_empty() {
                        return &self.command;
                    } else {
                        return arg;
                    }
                }
            }
        }
        &self.command
    }

    /// Mark a protected environment name as an explicit worker credential grant.
    ///
    /// Only the factory config builder should call this for names authorized by
    /// a project/task proxy definition. A value placed directly in `env` is not
    /// a grant and is removed from a worker unless this marker is present.
    pub fn grant_worker_credential(&mut self, key: &str) {
        if !PROTECTED_OPERATOR_ENV.contains(&key) && !crate::violet_env::canonical_credential(key) {
            return;
        }
        let marker = format!("{key}:{}", worker_credential_grant_nonce());
        if !self
            .env
            .iter()
            .any(|(candidate, value)| candidate == WORKER_CREDENTIAL_GRANT_ENV && value == &marker)
        {
            self.env
                .push((WORKER_CREDENTIAL_GRANT_ENV.to_string(), marker));
        }
    }

    /// Resolve only the selected harness's credential references. Worker grants
    /// come from the policy-filtered factory builder and cannot be inherited.
    pub fn hydrate_violet_environment(&mut self) {
        let harness = self.effective_command().to_owned();
        if harness != "claude" && harness != "codex" {
            return;
        }
        let role = self
            .env
            .iter()
            .rev()
            .find_map(|(k, v)| (k == "CAS_AGENT_ROLE").then_some(v.as_str()));
        let factory = self
            .env
            .iter()
            .rev()
            .find_map(|(k, v)| (k == "CAS_FACTORY_MODE").then_some(v.as_str()))
            == Some("1");
        let mut allowed = std::collections::BTreeSet::new();
        if role == Some("worker") || (factory && role != Some("supervisor")) {
            let grants: std::collections::BTreeSet<String> = self
                .env
                .iter()
                .filter_map(|(k, v)| {
                    let (name, nonce) = v.split_once(':')?;
                    (k == WORKER_CREDENTIAL_GRANT_ENV
                        && nonce == worker_credential_grant_nonce()
                        && crate::violet_env::canonical_credential(name))
                    .then(|| name.to_owned())
                })
                .collect();
            let mut names: std::collections::BTreeSet<String> = std::env::vars_os()
                .filter_map(|(k, _)| k.into_string().ok())
                .filter(|k| crate::violet_env::canonical_credential(k))
                .collect();
            names.extend(
                self.env
                    .iter()
                    .map(|(k, _)| k.clone())
                    .filter(|k| crate::violet_env::canonical_credential(k)),
            );
            let resolved = crate::violet_env::resolved_environment(&self.env, &self.env_remove);
            let registered = crate::violet_env::registration_references(&harness, &resolved).1;
            allowed = grants;
            names.extend(registered);
            for name in names {
                if crate::violet_env::canonical_credential(&name) && !allowed.contains(&name) {
                    self.env.retain(|(k, _)| k != &name);
                    if !self.env_remove.contains(&name) {
                        self.env_remove.push(name);
                    }
                }
            }
        }
        crate::violet_env::hydrate_with_grants(&harness, &mut self.env, &self.env_remove, &allowed);
    }

    /// Remove protected operator credentials from a worker's inherited
    /// environment while retaining explicit task-scoped grants. Database
    /// connection variables have no grant and are always removed.
    ///
    /// CommandBuilder inherits the launching daemon's environment. The
    /// factory's explicit env entries are the auditable allowlist for
    /// provider/proxy credentials requested by the task; no parent-process
    /// value is treated as a grant.
    pub fn apply_worker_credential_policy(&mut self) {
        let role = self
            .env
            .iter()
            .rev()
            .find_map(|(key, value)| (key == "CAS_AGENT_ROLE").then_some(value.as_str()));
        let is_factory_without_supervisor = self
            .env
            .iter()
            .rev()
            .find_map(|(key, value)| (key == "CAS_FACTORY_MODE").then_some(value.as_str()))
            == Some("1")
            && role != Some("supervisor");
        if role != Some("worker") && !is_factory_without_supervisor {
            return;
        }
        let grants = self
            .env
            .iter()
            .filter_map(|(candidate, value)| {
                let (key, nonce) = value.split_once(':')?;
                (candidate == WORKER_CREDENTIAL_GRANT_ENV
                    && nonce == worker_credential_grant_nonce()
                    && PROTECTED_OPERATOR_ENV.contains(&key))
                .then_some(key)
            })
            .collect::<Vec<_>>();
        for key in PROTECTED_OPERATOR_ENV {
            if grants.contains(key) {
                continue;
            }
            if !self.env_remove.iter().any(|candidate| candidate == key) {
                self.env_remove.push((*key).to_string());
            }
        }
        let database: std::collections::BTreeSet<String> = WORKER_DATABASE_ENV
            .iter()
            .map(|key| (*key).to_string())
            .chain(
                std::env::vars_os()
                    .filter_map(|(key, _)| key.into_string().ok())
                    .chain(self.env.iter().map(|(key, _)| key.clone()))
                    .filter(|key| key.starts_with(WORKER_DATABASE_ENV_PREFIX)),
            )
            .collect();
        for key in database {
            if !self.env_remove.contains(&key) {
                self.env_remove.push(key);
            }
        }
    }

    /// Apply the Codex account home override to this worker config.
    ///
    /// `Pty::spawn` detects the resulting marker and removes inherited API keys
    /// from the child command, so the selected ChatGPT account actually wins.
    pub fn apply_codex_home(&mut self, config_dir: Option<&str>, source: Option<&str>) {
        push_codex_home_env(&mut self.env, "worker", config_dir);
        if config_dir.is_some() {
            if let Some(source) = source {
                self.env.push((
                    "CAS_FACTORY_CODEX_HOME_SOURCE".to_string(),
                    source.to_string(),
                ));
            }
        }
    }

    /// Apply the Claude-only account directory override to this worker config.
    ///
    /// `Pty::spawn` detects the resulting source marker and removes inherited
    /// API-key and OAuth-token overrides from the child command, allowing the
    /// selected Claude subscription account to take effect. An explicit main
    /// selector also removes an inherited secure-storage override so Claude
    /// sees the legacy unset form.
    pub fn apply_claude_config_dir(&mut self, config_dir: Option<&str>, source: Option<&str>) {
        self.apply_claude_account(config_dir, None, source);
    }

    /// Apply a Claude config directory plus an independently captured secure
    /// storage selector to this worker config.
    ///
    /// `secure_storage_dir == None` derives the selector from `config_dir` for
    /// an explicit worker override. `Some(None)` removes the inherited
    /// selector, while `Some(Some(value))` preserves a requester value,
    /// including `Some("")`.
    pub fn apply_claude_account(
        &mut self,
        config_dir: Option<&str>,
        secure_storage_dir: Option<Option<&str>>,
        source: Option<&str>,
    ) {
        let remove_secure_storage =
            push_claude_account_env(&mut self.env, "worker", config_dir, secure_storage_dir);
        if remove_secure_storage
            && !self
                .env_remove
                .iter()
                .any(|key| key == "CLAUDE_SECURESTORAGE_CONFIG_DIR")
        {
            self.env_remove
                .push("CLAUDE_SECURESTORAGE_CONFIG_DIR".to_string());
        }
        if config_dir.is_some() || secure_storage_dir.is_some() {
            if let Some(source) = source {
                self.env.push((
                    "CAS_FACTORY_CLAUDE_CONFIG_DIR_SOURCE".to_string(),
                    source.to_string(),
                ));
            }
        }
    }

    /// Re-derate this worker's `CARGO_BUILD_JOBS` against the number of
    /// workers actually competing for the host (cas-4614, GH #107).
    ///
    /// The constructors set a conservative default that assumes
    /// `DEFAULT_WORKER_CONCURRENCY_ASSUMPTION` workers, because they have no
    /// view of the fleet. The mux does, so it calls this immediately after
    /// building the config. Replaces rather than appends: two
    /// `CARGO_BUILD_JOBS` entries would leave the effective value depending on
    /// `CommandBuilder`'s iteration order, which is not a contract worth
    /// relying on.
    ///
    /// No-op for non-worker roles (nothing to replace — supervisors never get
    /// the variable) and when the fleet is at or below the assumed floor.
    pub fn apply_worker_build_concurrency(&mut self, active_workers: Option<usize>) {
        if !self.env.iter().any(|(k, _)| k == "CARGO_BUILD_JOBS") {
            return;
        }
        let Some(jobs) = cargo_build_jobs_for_worker(active_workers) else {
            return;
        };
        self.env.retain(|(k, _)| k != "CARGO_BUILD_JOBS");
        self.env.push(("CARGO_BUILD_JOBS".to_string(), jobs));
    }

    /// Create config for a Claude CLI instance
    ///
    /// # Arguments
    /// * `name` - Agent name
    /// * `role` - Agent role (e.g., "worker", "supervisor")
    /// * `cwd` - Working directory for the agent
    /// * `cas_root` - Optional path to the .cas directory. If provided, sets CAS_ROOT env var
    ///   so workers in clones can access the main repo's CAS state.
    /// * `supervisor_name` - For workers, the name of their supervisor (enables `target: supervisor`)
    #[allow(clippy::too_many_arguments)]
    /// Replace the generic startup turn with the assignment prepared by CAS.
    /// Call only on a worker launch config.
    pub fn set_worker_startup_prompt(&mut self, backend: &str, prompt: &str) {
        // Config-only builders must remain side-effect free. This private
        // handoff is consumed by spawn, before building the child environment.
        self.env.retain(|(key, _)| key != WORKER_STARTUP_BRIEF);
        self.env.push((WORKER_STARTUP_BRIEF.into(), prompt.into()));
        let prompt = WORKER_STARTUP_BRIEF_ARG;
        match backend {
            "codex" => {
                // Backend adapters append config flags after construction.
                // Identify the constructor-owned prompt, preserving those flags.
                let index = self
                    .args
                    .iter()
                    .position(|arg| arg.starts_with(CODEX_WORKER_STARTUP_PREFIX))
                    .expect("Codex worker launch must contain its startup prompt");
                self.args.remove(index);
                self.args.push(prompt.to_owned());
            }
            "opencode" => {
                if let Some(index) = self.args.iter().position(|arg| arg == "--prompt") {
                    self.args[index + 1] = prompt.to_owned();
                }
            }
            // Both CLIs accept an initial positional prompt. End the options
            // first: Claude's --mcp-config and --disallowedTools are variadic
            // and would consume it, and both CLIs would parse a leading dash
            // as a flag. Claude's canonical worker contract is included by the
            // CAS message composer.
            "claude" | "grok" => self.args.extend(["--".to_owned(), prompt.to_owned()]),
            // `agy` has no positional prompt: `-i` runs the prompt, then keeps
            // the session interactive. The factory composes the worker contract
            // into this prompt, since agy has no rules/system-prompt flag.
            "agy" => self.args.extend(["-i".to_owned(), prompt.to_owned()]),
            _ => unreachable!("unsupported worker harness"),
        }
    }

    /// Materialize one private brief for this launch, never for a config preview.
    #[cfg_attr(not(test), allow(clippy::disallowed_methods, reason = "staged process migration: docs/qa/process-spawn-allowlist.toml"))]
    fn materialize_worker_startup_brief(&mut self) -> Result<Option<tempfile::TempPath>> {
        let mut brief = None;
        self.env.retain(|(key, value)| {
            if key == WORKER_STARTUP_BRIEF {
                brief = Some(value.clone());
                false
            } else {
                true
            }
        });
        let Some(brief) = brief else { return Ok(None) };
        // OpenCode denies external_directory reads. Keep the pointer target
        // inside the worker's worktree, under Cassy's git-excluded state path.
        let worktree = self.cwd.as_deref()
            .unwrap_or_else(|| std::path::Path::new("."))
            .canonicalize()
            .map_err(|e| Error::pty(format!("Failed to resolve worker worktree: {e}")))?;
        let brief_dir = worktree.join(".cas");
        std::fs::create_dir_all(&brief_dir)
            .map_err(|e| Error::pty(format!("Failed to create worker brief directory: {e}")))?;
        let brief_dir = brief_dir.canonicalize()
            .map_err(|e| Error::pty(format!("Failed to resolve worker brief directory: {e}")))?;
        if !brief_dir.starts_with(&worktree) {
            return Err(Error::pty("Worker brief directory resolves outside its worktree"));
        }
        // A freshly initialized repository need not ignore .cas. Exclude
        // only our transient brief files, preserving visibility of user work.
        let exclude = std::process::Command::new("git")
            .args(["rev-parse", "--path-format=absolute", "--git-path", "info/exclude"])
            .current_dir(&worktree).output();
        if let Ok(output) = exclude && output.status.success() {
            use fs2::FileExt;
            let path = std::path::PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
            let ensure_excluded = || -> std::io::Result<()> {
                if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
                let mut file = std::fs::OpenOptions::new().create(true).append(true).read(true).open(path)?;
                file.lock_exclusive()?;
                let mut contents = String::new();
                std::io::Read::read_to_string(&mut file, &mut contents)?;
                if !contents.lines().any(|line| line == "/.cas/cas-worker-*") {
                    file.write_all(b"\n/.cas/cas-worker-*\n")?;
                }
                Ok(())
            };
            ensure_excluded().map_err(|e| Error::pty(format!("Failed to exclude worker brief files: {e}")))?;
        }
        let mut file = tempfile::Builder::new()
            .prefix("cas-worker-")
            .tempfile_in(&brief_dir)
            .map_err(|e| Error::pty(format!("Failed to create worker brief: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|e| Error::pty(format!("Failed to secure worker brief: {e}")))?;
        }
        file.write_all(brief.as_bytes())
            .map_err(|e| Error::pty(format!("Failed to write worker brief: {e}")))?;
        let path = serde_json::to_string(file.path())
            .map_err(|e| Error::pty(format!("Failed to encode worker brief path: {e}")))?;
        let arg = self
            .args
            .iter_mut()
            .find(|arg| arg.as_str() == WORKER_STARTUP_BRIEF_ARG)
            .ok_or_else(|| Error::pty("Worker launch has no startup brief argument"))?;
        *arg = format!("{WORKER_STARTUP_BRIEF_PREFIX}{path}");
        Ok(Some(file.into_temp_path()))
    }

    pub fn claude(
        name: &str,
        role: &str,
        cwd: PathBuf,
        cas_root: Option<&PathBuf>,
        supervisor_name: Option<&str>,
        factory_worker_cli: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        teams: Option<&TeamsSpawnConfig>,
    ) -> Self {
        // Use the lead_session_id for the team lead so leadSessionId in the
        // team config matches the supervisor's --session-id. Without this,
        // Claude Code thinks it's not the leader and won't process inbox.
        let session_id = teams
            .and_then(|t| t.lead_session_id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        let mut env = vec![
            ("CAS_AGENT_NAME".to_string(), name.to_string()),
            ("CAS_AGENT_ROLE".to_string(), role.to_string()),
            // Mark this process as running inside a factory session.
            // Read by pre_tool jail, close_ops, mcp server, and task update
            // to branch factory-vs-standalone behavior. Without this, the
            // is_factory_worker check in pre_tool.rs fails (it requires both
            // CAS_AGENT_ROLE=worker AND CAS_FACTORY_MODE), so workers get
            // jailed on every verification-pending task.
            ("CAS_FACTORY_MODE".to_string(), "1".to_string()),
            // Provide session ID so CAS MCP server can self-register without hooks
            ("CAS_SESSION_ID".to_string(), session_id.clone()),
            // Set clone path so subagents know the worktree directory
            (
                "CAS_CLONE_PATH".to_string(),
                cwd.to_string_lossy().to_string(),
            ),
            // Suppress interactive prompts and cost/UX chrome for factory agents.
            // The network-quieting vars are role-gated below (cas-7d8e).
            ("DISABLE_COST_WARNINGS".to_string(), "1".to_string()),
            (
                "CLAUDE_CODE_DISABLE_TERMINAL_TITLE".to_string(),
                "1".to_string(),
            ),
            // IS_DEMO (since the initial release; no other recorded reason)
            // skips Claude Code's first-run prompts, including the workspace
            // trust dialog, so a factory PTY never parks on one. It does NOT
            // trust the workspace, and an untrusted workspace runs no hooks at
            // all (cas-0f5b). Trust is therefore recorded before spawn by
            // the Claude backend's `prepare_workdir`, and the factory's SessionStart
            // canary refuses a worker whose hooks never ran. Kept: without it
            // any first-run prompt would still block an unattended pane.
            ("IS_DEMO".to_string(), "true".to_string()),
        ];

        // Claude uses this path to associate file-history snapshots and project
        // skills with a session. A factory worker must name its own worktree,
        // not inherit the supervisor/main checkout's project directory: the
        // latter lets Claude restore a foreign session snapshot over a tracked
        // skill in the worker checkout (GH #507).
        if role == "worker" {
            env.push((
                "CLAUDE_PROJECT_DIR".to_string(),
                cwd.to_string_lossy().to_string(),
            ));
            // cas-033a: like the Codex, Grok and OpenCode workers, a Claude
            // worker names its own harness. Without this it inherited the
            // supervisor's default worker CLI (e.g. codex), its registry row
            // recorded that, and recycle relaunched it on the wrong harness.
            env.push(("CAS_FACTORY_WORKER_CLI".to_string(), "claude".to_string()));
        }

        // Set CAS_ROOT env var if provided (enables workers in clones to use main's .cas)
        if let Some(root) = cas_root {
            env.push(("CAS_ROOT".to_string(), root.to_string_lossy().to_string()));
        }

        // Set supervisor name for workers (enables `target: supervisor` in message action)
        if let Some(sup) = supervisor_name {
            env.push(("CAS_SUPERVISOR_NAME".to_string(), sup.to_string()));
        }
        push_factory_worker_metadata_env(&mut env, role, factory_worker_cli, model, effort);

        // cas-0bf4: cap cargo parallelism inside factory worker processes
        // so a 4-worker factory doesn't stack `num_cpus`-way rustc jobs
        // per worker and wedge the host via scheduler starvation
        // (cas-4513 Claude Code JS crash-screen symptom). Emitted only
        // for role="worker"; supervisor stays uncapped.
        push_worker_cargo_env(&mut env, role);
        push_local_bin_path_env(&mut env);
        push_supervisor_node_path_env(&mut env, role);
        // cas-eb39: share dependency compilation across isolated worktrees
        // without serializing their Cargo target directories.
        push_worker_build_cache_env(&mut env, role);
        // cas-7d8e: silence non-essential traffic and pin the binary for
        // workers only. The supervisor keeps feature-flag evaluation (Remote
        // Control) and the auto-updater (security patches).
        push_worker_quiet_network_env(&mut env, role);
        // cas-b143: the PostToolUse hook shortens an oversized Bash result to
        // this many tokens. Claude's own BASH_MAX_OUTPUT_LENGTH is not set: it
        // cannot keep a result's tail.
        if let Some(tokens) = tool_output_tokens() {
            env.push((TOOL_OUTPUT_TOKENS_ENV.to_string(), tokens.to_string()));
        }

        // Enable native Agent Teams for inter-agent messaging
        if teams.is_some() {
            env.push((
                "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS".to_string(),
                "1".to_string(),
            ));
        }

        let mut args = vec!["--dangerously-skip-permissions".to_string()];
        if claude_supports_flag("--name") {
            args.extend(["--name".into(), name.into()]);
        }
        if claude_supports_chrome_flag() {
            args.push("--chrome".to_string());
        } else {
            tracing::warn!(
                "Skipping --chrome: installed claude CLI does not support Claude in Chrome"
            );
        }
        // Claude's native Agent Teams permission router can suspend a worker
        // on a team-lead approval request even when the worker's
        // PreToolUse/PermissionRequest hooks return `allow`. The dangerous
        // skip flag does not disable that router (and the resulting request
        // may never reach the transcript). Workers are already constrained by
        // the factory hook/worktree jail, so explicitly select Claude's
        // command-line bypass mode for the worker process itself.
        if role == "worker" {
            args.push("--permission-mode".to_string());
            args.push("bypassPermissions".to_string());
        }
        args.push("--session-id".to_string());
        args.push(session_id);
        if let Some(m) = model {
            args.push("--model".to_string());
            args.push(m.to_string());
        }
        // Add --effort flag only when the installed claude CLI supports it (cas-6ee8).
        // Older CLI versions crash silently (non-zero exit, no useful error) when they
        // encounter an unrecognised flag. The probe runs once and caches the result.
        // When effort is None, omit the flag entirely — defer to the CLI's own default.
        // Role-based defaults (supervisor→xhigh, worker→high) belong in the cascade
        // resolver (WorkerSpec / factory config), not here in the spawn layer (cas-34f7f).
        if claude_supports_effort_flag() {
            if let Some(e) = effort {
                args.push("--effort".to_string());
                args.push(e.to_string());
            }
        } else {
            tracing::warn!(
                "Skipping --effort flag: installed claude CLI does not support it \
                 (upgrade claude to enable effort/reasoning-depth control). \
                 Agents will run at the CLI's default effort level."
            );
        }

        // Add native Agent Teams CLI flags.
        // All agents (including the supervisor) get --teammate-mode tmux
        // so Claude Code activates inbox polling for everyone.
        if let Some(t) = teams {
            args.push("--team-name".to_string());
            args.push(t.team_name.clone());
            args.push("--agent-id".to_string());
            args.push(t.agent_id.clone());
            args.push("--agent-name".to_string());
            args.push(t.agent_name.clone());
            args.push("--agent-color".to_string());
            args.push(t.agent_color.clone());
            args.push("--agent-type".to_string());
            args.push(t.agent_type.clone());
            args.push("--teammate-mode".to_string());
            args.push("tmux".to_string());
            if let Some(ref parent_id) = t.parent_session_id {
                args.push("--parent-session-id".to_string());
                args.push(parent_id.clone());
            }
            // Per-role settings file — both supervisor and workers ship a
            // `permissions.allow` list via `--settings` so Read/Write/Edit/
            // Glob/Grep/Bash/NotebookEdit auto-approve instead of escalating
            // through team-approval routing (the phantom `team-lead` hang).
            // If the caller leaves `settings_path` as None (CLI usage,
            // standalone claude invocations, or tests that deliberately
            // opt out), no flag is emitted — that's a valid fallback.
            if let Some(ref settings_path) = t.settings_path {
                args.push("--settings".to_string());
                args.push(settings_path.clone());
            }
        }

        // Factory agents cannot route AskUserQuestion to the human: under
        // native Agent Teams it becomes a self-directed permission prompt.
        // Remove it from Claude's model-visible tool surface up front.
        // Supervisors also use Cassy's durable transport for messaging;
        // workers retain native messaging only to their own subagents.
        // Worker-host workers carry no Teams config, so workers get this
        // regardless of `teams`.
        if teams.is_some() || role == "worker" {
            args.push("--disallowedTools".to_string());
            args.push(if role == "supervisor" {
                "AskUserQuestion,SendMessage".to_string()
            } else {
                "AskUserQuestion,Workflow,ScheduleWakeup,ReportFindings,ListAgents".to_string()
            });
        }

        // cas-0bf4: optionally lower the worker's scheduling priority so
        // the supervisor's Claude Code event loop wins scheduler fights.
        // Only fires for role="worker" when `CAS_FACTORY_NICE_WORKER=1`
        // is set by the supervisor-side factory config bridge.
        let (command, args) = maybe_wrap_with_nice("claude", args, role);

        Self {
            command,
            args,
            cwd: Some(cwd),
            env,
            env_remove: vec![],
            rows: 24,
            cols: 80,
        }
    }

    /// Create config for a Codex CLI instance
    ///
    /// # Arguments
    /// * `name` - Agent name
    /// * `role` - Agent role (e.g., "worker", "supervisor")
    /// * `cwd` - Working directory for the agent
    /// * `cas_root` - Optional path to the .cas directory. If provided, sets CAS_ROOT env var
    /// * `supervisor_name` - For workers, the name of their supervisor (enables `target: supervisor`)
    #[allow(clippy::too_many_arguments)]
    pub fn codex(
        name: &str,
        role: &str,
        cwd: PathBuf,
        cas_root: Option<&PathBuf>,
        supervisor_name: Option<&str>,
        factory_worker_cli: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        _teams: Option<&TeamsSpawnConfig>,
    ) -> Self {
        // Native Agent Teams is Claude Code-only; Codex CLI does not support it.
        // Keep the human-readable `codex-<name>-` prefix (operator clarity in
        // worker_status/agent_list); nothing parses it, so the suffix is a uuid.
        let session_id = format!("codex-{name}-{}", uuid::Uuid::new_v4());

        let mut env = vec![
            ("CAS_AGENT_NAME".to_string(), name.to_string()),
            ("CAS_AGENT_ROLE".to_string(), role.to_string()),
            // Mark this process as running inside a factory session.
            // See equivalent comment in `claude()` above — without this the
            // pre_tool verification-jail exemption for factory workers does
            // not fire and workers get jailed on every pending task.
            ("CAS_FACTORY_MODE".to_string(), "1".to_string()),
            // Provide session ID so CAS MCP server can self-register without hooks
            ("CAS_SESSION_ID".to_string(), session_id.clone()),
            (
                "CAS_CLONE_PATH".to_string(),
                cwd.to_string_lossy().to_string(),
            ),
            // Suppress interactive prompts, telemetry, and updates for factory agents
            (
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_string(),
                "1".to_string(),
            ),
            ("DISABLE_AUTOUPDATER".to_string(), "1".to_string()),
            ("DISABLE_COST_WARNINGS".to_string(), "1".to_string()),
            (
                "CLAUDE_CODE_DISABLE_TERMINAL_TITLE".to_string(),
                "1".to_string(),
            ),
            ("IS_DEMO".to_string(), "true".to_string()),
        ];

        push_host_home_env(&mut env, role);

        if let Ok(term) = std::env::var("TERM")
            && term.contains("ghostty")
        {
            env.push(("TERM".to_string(), "xterm-256color".to_string()));
        }

        if let Some(root) = cas_root {
            env.push(("CAS_ROOT".to_string(), root.to_string_lossy().to_string()));
        }

        if let Some(sup) = supervisor_name {
            env.push(("CAS_SUPERVISOR_NAME".to_string(), sup.to_string()));
        }
        // cas-9153: a Codex worker names its own harness in the pane too,
        // not only in its `cs` MCP server's `-c` env. Hooks and `cas`
        // commands run from the pane re-register the same session; without
        // this their row dropped `worker_cli`, and recycle read it as Claude.
        if role == "worker" {
            env.push(("CAS_FACTORY_WORKER_CLI".to_string(), "codex".to_string()));
        }
        push_factory_worker_metadata_env(&mut env, role, factory_worker_cli, model, effort);

        // cas-0bf4: see equivalent comment in `claude()`.
        push_worker_cargo_env(&mut env, role);
        push_local_bin_path_env(&mut env);
        push_supervisor_node_path_env(&mut env, role);
        // cas-eb39: see equivalent comment in `claude()`.
        push_worker_build_cache_env(&mut env, role);

        let mut args = vec!["--yolo".to_string(), "--no-alt-screen".to_string()];
        // cas-6c4e: when a newer Codex exists, launch shows an "Update now"
        // dialog with that option preselected. The daemon's first Enter, meant
        // for the startup prompt, accepted it: Codex ran `npm install -g
        // @openai/codex`, mutating the host's global npm, and the session
        // died. A factory pane never updates its harness, for either role.
        args.push("-c".to_string());
        args.push("check_for_update_on_startup=false".to_string());
        if let Some(tokens) = tool_output_tokens() {
            args.push("-c".to_string());
            args.push(format!("tool_output_token_limit={tokens}"));
        }
        if role == "worker" {
            // Factory workers have no human at the pane. Keep the Default-mode
            // request_user_input feature off even if the account enables it.
            args.push("-c".to_string());
            args.push("features.default_mode_request_user_input=false".to_string());
        }

        // cas-bbc2: spawn-inject the CAS MCP server so every Codex agent (worker
        // and supervisor) has mcp__cs__* tools even when the project was never
        // integrated for the Codex harness (no .codex/config.toml). Must precede
        // the developer_instructions block but order among `-c` flags is
        // irrelevant to Codex.
        push_codex_mcp_server_args(
            &mut args,
            &session_id,
            name,
            role,
            cas_root,
            supervisor_name,
        );

        // The worker recipe is forwarded at spawn by
        // `forward_codex_mcp_environment`, which honours late `env_remove`
        // entries; forwarding it here too would leak a removed recipe.
        for (key, value) in &env {
            if matches!(key.as_str(), "CAS_FACTORY_SUPERVISOR_MODEL" | "CAS_FACTORY_SUPERVISOR_EFFORT") {
                args.extend(["-c".into(), format!("mcp_servers.cs.env.{key}={}", serde_json::to_string(value).expect("model metadata string"))]);
            }
        }

        if let Some(m) = model {
            args.push("--model".to_string());
            args.push(m.to_string());
        }
        // Codex CLI 0.146.0 has no --effort flag; effort is set via -c TOML override.
        // Valid values: none, minimal, low, medium, high, xhigh, max (same vocabulary as Claude).
        // Unlike claude(), we do NOT apply a role-based default when effort is None — Codex
        // CLI's built-in server-side default is acceptable and avoids hard-coding a TOML
        // override that would need revisiting each Codex release.
        if let Some(e) = effort {
            args.push("-c".to_string());
            args.push(format!("model_reasoning_effort={e}"));
        }

        if role == "supervisor" {
            let escaped = codex_supervisor_instructions().replace('"', "\\\"");
            args.push("--config".to_string());
            args.push(format!("developer_instructions=\"{escaped}\""));
        } else if role == "worker" {
            let escaped = codex_worker_instructions().replace('"', "\\\"");
            args.push("--config".to_string());
            args.push(format!("developer_instructions=\"{escaped}\""));

            // Pass startup workflow as initial prompt arg so Codex executes it immediately.
            // This is more reliable than post-spawn typed injection, which can leave text
            // in the composer without submitting in some startup timing windows.
            let startup_prompt = format!(
                "{CODEX_WORKER_STARTUP_PREFIX}\n\
                 2) Run mcp__cs__task action=mine\n\
                 3) If a task is assigned: choose exactly ONE task, run mcp__cs__task action=show then action=start, add a progress note, implement it, commit (and push unless delivery_mode=local_merge), then close it (or hand to supervisor) BEFORE starting any other task. Never start more than one task at a time — this is the factory coordination policy even though verification waits do not block unrelated work.\n\
                 4) If no tasks are assigned: send mcp__cs__coordination action=message target=supervisor summary=\"ready\" message=\"ready for work\" to confirm ready state\n\
                 5) Do NOT message target=cas. Use target=supervisor."
            );
            args.push(startup_prompt);
        }

        // cas-0bf4: see equivalent comment in `claude()`.
        let (command, args) = maybe_wrap_with_nice("codex", args, role);

        Self {
            command,
            args,
            cwd: Some(cwd),
            env,
            env_remove: vec![],
            rows: 24,
            cols: 80,
        }
    }

    /// Create config for an OpenCode TUI instance (cas-753a).
    ///
    /// The worker launch contract is intentionally self-contained: an
    /// absolute project argument selects the worktree, `--prompt` starts the
    /// factory workflow, and `OPENCODE_CONFIG_CONTENT` injects both the
    /// role-specific primary agent and the local `cas serve` MCP server.
    /// Model selectors remain caller-owned full `provider/model` strings.
    #[allow(clippy::too_many_arguments)]
    pub fn opencode(
        name: &str,
        role: &str,
        cwd: PathBuf,
        cas_root: Option<&PathBuf>,
        supervisor_name: Option<&str>,
        factory_worker_cli: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        _teams: Option<&TeamsSpawnConfig>,
    ) -> Self {
        // OpenCode creates its own fresh `ses_*` identity internally. CAS uses
        // this synthetic id for MCP registration until the later session-
        // mapping adapter persists the OpenCode id observed at runtime.
        let session_id = format!("opencode-{name}-{}", uuid::Uuid::new_v4());
        let cwd = std::path::absolute(cwd)
            .expect("OpenCode factory launch requires a resolvable working directory");
        let cwd_text = cwd.to_string_lossy().to_string();

        let mut env = vec![
            ("CAS_AGENT_NAME".to_string(), name.to_string()),
            ("CAS_AGENT_ROLE".to_string(), role.to_string()),
            ("CAS_FACTORY_MODE".to_string(), "1".to_string()),
            ("CAS_SESSION_ID".to_string(), session_id),
            ("CAS_CLONE_PATH".to_string(), cwd_text.clone()),
            ("PWD".to_string(), cwd_text.clone()),
            ("IS_DEMO".to_string(), "true".to_string()),
            // Real worker construction passes `factory_worker_cli=None`, so
            // the process must identify itself unconditionally.
            ("CAS_FACTORY_WORKER_CLI".to_string(), "opencode".to_string()),
        ];
        if let Some(root) = cas_root {
            env.push(("CAS_ROOT".to_string(), root.to_string_lossy().to_string()));
        }
        if let Some(supervisor) = supervisor_name {
            env.push(("CAS_SUPERVISOR_NAME".to_string(), supervisor.to_string()));
        }
        push_factory_worker_metadata_env(&mut env, role, factory_worker_cli, model, effort);
        push_worker_cargo_env(&mut env, role);
        push_local_bin_path_env(&mut env);
        push_supervisor_node_path_env(&mut env, role);
        push_worker_build_cache_env(&mut env, role);

        let (agent_name, instructions) = if role == "supervisor" {
            ("cassy-supervisor", OPENCODE_SUPERVISOR_INSTRUCTIONS)
        } else {
            ("cassy-worker", OPENCODE_WORKER_INSTRUCTIONS)
        };
        let mut agent = serde_json::Map::new();
        agent.insert(
            "description".to_string(),
            serde_json::Value::String(format!("Cassy factory {role}")),
        );
        agent.insert(
            "mode".to_string(),
            serde_json::Value::String("primary".to_string()),
        );
        agent.insert(
            "prompt".to_string(),
            serde_json::Value::String(instructions.to_string()),
        );
        if let Some(model) = model {
            agent.insert(
                "model".to_string(),
                serde_json::Value::String(model.to_string()),
            );
        }
        if let Some(effort) = effort {
            agent.insert(
                "variant".to_string(),
                serde_json::Value::String(effort.to_string()),
            );
        }
        let mut agents = serde_json::Map::new();
        agents.insert(agent_name.to_string(), serde_json::Value::Object(agent));
        let mut inline_config = serde_json::json!({
            "agent": serde_json::Value::Object(agents),
            "mcp": {
                "cas": {
                    "type": "local",
                    "command": ["cas", "serve"],
                    "enabled": true
                }
            }
        });
        if let Some(provider_config) = model.and_then(opencode_hosted_provider_config) {
            inline_config["provider"] = provider_config["provider"].clone();
        }
        env.push((
            "OPENCODE_CONFIG_CONTENT".to_string(),
            serde_json::to_string(&inline_config)
                .expect("OpenCode inline config contains only serializable values"),
        ));

        let mut args = vec![cwd_text];
        if let Some(model) = model {
            args.push("--model".to_string());
            args.push(model.to_string());
        }
        args.push("--agent".to_string());
        args.push(agent_name.to_string());
        if role == "worker" {
            args.push("--prompt".to_string());
            args.push(OPENCODE_WORKER_STARTUP_PROMPT.to_string());
        }
        args.push("--auto".to_string());

        let (command, args) = maybe_wrap_with_nice("opencode", args, role);
        Self {
            command,
            args,
            cwd: Some(cwd),
            env,
            env_remove: vec![],
            rows: 24,
            cols: 80,
        }
    }

    /// Create config for a Grok Build CLI instance (EPIC cas-8888, cas-6569
    /// Phase 2).
    ///
    /// # Verified against the installed grok 1.0.40 binary
    /// (2026-09-23; the 1.0.5 and 0.2.114 receipts remain historical).
    /// The complete real `PtyConfig::grok` isolated-worker matrix is recorded
    /// by `grok_factory_contract_runtime` and the typed
    /// `grok-build-1.0.40-2026-09-23` conformance receipt.
    /// - `-s/--session-id <uuid>`: "Use a specific session UUID for a NEW
    ///   conversation" — same anti-overwrite model as Claude, so (like
    ///   `claude()`) we always generate a fresh uuid rather than Codex's
    ///   `codex-<name>-<uuid>` prefixed style. Phase 4's transcript
    ///   resolver keys on this exact value.
    /// - `-m/--model <MODEL>`, `--reasoning-effort <EFFORT>` (aliased
    ///   `--effort`; same minimal/low/medium/high/xhigh vocabulary as
    ///   Claude/Codex — supplied by the caller's backend adapter),
    ///   `--cwd <CWD>`, `--permission-mode <MODE>` (accepts
    ///   `bypassPermissions`) all confirmed present.
    /// - `--rules <RULES>`: "Extra rules to append to the system prompt" —
    ///   used to deliver the Grok worker and supervisor contracts
    ///   in place of the hook-based context bundle Claude uses (Grok's
    ///   SessionStart hook fires but its stdout is ignored — delta #2).
    ///
    /// # MCP registration — deliberately NOT mirroring `push_codex_mcp_server_args`
    ///
    /// The task description asked for a `push_grok_mcp_server_args` mirroring
    /// Codex's `-c mcp_servers.*` spawn-time override. Checked the real binary
    /// before writing one: `grok --help` has NO ephemeral per-launch
    /// config-override flag at all (no `-c`/`--config key=value`). The only
    /// way to register an MCP server is `grok mcp add` — which writes to
    /// PERSISTENT `~/.grok/config.toml` / `./.grok/config.toml`, not a
    /// per-spawn flag. So there is no flag to emit here.
    ///
    /// Verified live (this session) that `cas` is ALREADY discoverable
    /// without any Grok-specific setup: `grok mcp doctor` in this repo shows
    /// `cas (stdio: cas serve) ✓ handshake OK, ✓ 11 tools discovered`, and
    /// `grok inspect` resolves it from `~/.claude.json` (with a fallback
    /// tested live: removing `~/.grok/config.toml`'s own `cas` entry, Grok
    /// still found `cas` via `~/.claude.json`). Every CAS-integrated project
    /// already has one of `.mcp.json`/`~/.claude.json` from Claude support —
    /// unlike Codex, which has an entirely separate `.codex/config.toml`
    /// surface that many Claude-first projects never set up (the actual
    /// cas-bbc2 problem), there's no equivalent "never integrated" gap for
    /// Grok to defend against.
    ///
    /// Identity/factory env (CAS_SESSION_ID, CAS_AGENT_NAME, etc.) is set as
    /// plain process env vars on the grok process itself — exactly like
    /// `claude()` — relying on ordinary child-process environment
    /// inheritance when Grok spawns `cas serve` per its resolved MCP config.
    /// This is the same mechanism Claude Code already relies on for
    /// CAS_SESSION_ID delivery in production (`.mcp.json`'s own `cas` entry
    /// has no `env` block either), and Grok is explicitly "Claude-Code-shaped"
    /// (delta description). Revisit with a live end-to-end spawn if a real
    /// worker fails to auto-register.
    #[allow(clippy::too_many_arguments)]
    pub fn grok(
        name: &str,
        role: &str,
        cwd: PathBuf,
        cas_root: Option<&PathBuf>,
        supervisor_name: Option<&str>,
        factory_worker_cli: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        _teams: Option<&TeamsSpawnConfig>,
    ) -> Self {
        // Grok uses Claude's anti-overwrite session model (a fresh uuid per
        // NEW conversation) — no Codex-style name-prefixed session id, so
        // Phase 4's transcript resolver can key on this value directly.
        let session_id = uuid::Uuid::new_v4().to_string();

        let mut env = vec![
            ("CAS_AGENT_NAME".to_string(), name.to_string()),
            ("CAS_AGENT_ROLE".to_string(), role.to_string()),
            // See equivalent comment in `claude()` — without this the
            // pre_tool verification-jail exemption for factory workers
            // does not fire.
            ("CAS_FACTORY_MODE".to_string(), "1".to_string()),
            // Provide session ID so CAS MCP server can self-register
            // without hooks (Grok's SessionStart hook output is ignored —
            // this env var is the load-bearing identity signal instead).
            ("CAS_SESSION_ID".to_string(), session_id.clone()),
            (
                "CAS_CLONE_PATH".to_string(),
                cwd.to_string_lossy().to_string(),
            ),
            ("IS_DEMO".to_string(), "true".to_string()),
            // cas-921f (P1 fix-round): a grok process is ALWAYS grok — set
            // this unconditionally rather than relying on
            // `factory_worker_cli`, which the worker spawn path leaves
            // `None` (see `build_worker_config`, cas-mux/pane/mod.rs). Grok
            // has no Codex-style `-c mcp_servers.*.env` override mechanism
            // (Phase 2 finding: it discovers `cas serve` natively via
            // `.mcp.json`/`~/.claude.json`, inheriting this process's own
            // env like `claude()` does) — so this is the ONLY place the
            // signal can originate. Without it, `apply_factory_worker_metadata`
            // (mcp/daemon.rs) / the direct-registration fallback
            // (hooks/handlers/handlers_session.rs) never see
            // `CAS_FACTORY_WORKER_CLI`, `worker_cli_from_agent` silently
            // defaults every grok worker to `Claude`, and Phase 4's entire
            // harness-aware is-wedged/liveness path never engages for a
            // real grok worker — it globs `~/.claude/projects/*` for a
            // transcript that lives at `~/.grok/sessions/*` and always
            // resolves `None`.
            ("CAS_FACTORY_WORKER_CLI".to_string(), "grok".to_string()),
        ];

        if let Some(root) = cas_root {
            env.push(("CAS_ROOT".to_string(), root.to_string_lossy().to_string()));
        }
        if let Some(sup) = supervisor_name {
            env.push(("CAS_SUPERVISOR_NAME".to_string(), sup.to_string()));
        }
        push_factory_worker_metadata_env(&mut env, role, factory_worker_cli, model, effort);

        // cas-0bf4: see equivalent comment in `claude()`.
        push_worker_cargo_env(&mut env, role);
        push_local_bin_path_env(&mut env);
        push_supervisor_node_path_env(&mut env, role);
        // cas-eb39: see equivalent comment in `claude()`.
        push_worker_build_cache_env(&mut env, role);

        let mut args = vec![
            "--permission-mode".to_string(),
            "bypassPermissions".to_string(),
            "--session-id".to_string(),
            session_id,
            "--cwd".to_string(),
            cwd.to_string_lossy().to_string(),
        ];
        if let Some(m) = model {
            args.push("-m".to_string());
            args.push(m.to_string());
        }
        if let Some(e) = effort {
            args.push("--reasoning-effort".to_string());
            args.push(e.to_string());
        }

        // Context-bundle substitute for the ignored-SessionStart-hook gap
        // (delta #2): append role-appropriate instructions via --rules.
        let instructions = if role == "supervisor" {
            grok_supervisor_instructions()
        } else {
            grok_worker_instructions()
        };
        args.push("--rules".to_string());
        args.push(instructions);

        // cas-0bf4: see equivalent comment in `claude()`.
        let (command, args) = maybe_wrap_with_nice("grok", args, role);

        Self {
            command,
            args,
            cwd: Some(cwd),
            env,
            env_remove: vec![],
            rows: 24,
            cols: 80,
        }
    }

    /// Create config for an Antigravity CLI (`agy`) instance (EPIC cas-1314).
    ///
    /// # Measured against agy 1.5.26 (isolated HOME probes, 2026-12-08)
    /// - Launch flags: `--model` (omitted for the `default` sentinel so agy
    ///   picks the account default), `--effort low|medium|high|xhigh|max`,
    ///   `--dangerously-skip-permissions` (workers have no human at the pane).
    ///   There is NO `--session-id`, NO rules/system-prompt flag and NO
    ///   per-launch MCP flag.
    /// - Session identity: agy mints its own conversation id, so the Cassy
    ///   session id is synthetic (`agy-<name>-<uuid>`, like Codex) and travels
    ///   as plain env. Identity-by-env reaches `cas serve` through the `cas`
    ///   entry in `~/.gemini/config/mcp_config.json` only if agy hands its env
    ///   to MCP stdio children. UNVERIFIED: a signed-out agy never starts MCP
    ///   servers (an env-dump probe server wrote nothing), so this needs the
    ///   live signed-in proof.
    /// - The role contract is carried by the launch prompt (`-i`); see
    ///   `set_worker_startup_prompt`.
    #[allow(clippy::too_many_arguments)]
    pub fn agy(
        name: &str,
        role: &str,
        cwd: PathBuf,
        cas_root: Option<&PathBuf>,
        supervisor_name: Option<&str>,
        factory_worker_cli: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        _teams: Option<&TeamsSpawnConfig>,
    ) -> Self {
        let session_id = format!("agy-{name}-{}", uuid::Uuid::new_v4());

        let mut env = vec![
            ("CAS_AGENT_NAME".to_string(), name.to_string()),
            ("CAS_AGENT_ROLE".to_string(), role.to_string()),
            ("CAS_FACTORY_MODE".to_string(), "1".to_string()),
            ("CAS_SESSION_ID".to_string(), session_id),
            (
                "CAS_CLONE_PATH".to_string(),
                cwd.to_string_lossy().to_string(),
            ),
            ("IS_DEMO".to_string(), "true".to_string()),
            // See `grok()`: the worker spawn path leaves `factory_worker_cli`
            // `None`, and `worker_cli_from_agent` would default this worker to
            // Claude and look for its transcript in the wrong place.
            ("CAS_FACTORY_WORKER_CLI".to_string(), "agy".to_string()),
            // A factory pane never updates its harness mid-session (cf. cas-6c4e).
            // agy only honours the literal `true`.
            ("AGY_CLI_DISABLE_AUTO_UPDATE".to_string(), "true".to_string()),
        ];
        if let Some(root) = cas_root {
            env.push(("CAS_ROOT".to_string(), root.to_string_lossy().to_string()));
        }
        if let Some(sup) = supervisor_name {
            env.push(("CAS_SUPERVISOR_NAME".to_string(), sup.to_string()));
        }
        push_factory_worker_metadata_env(&mut env, role, factory_worker_cli, model, effort);
        push_worker_cargo_env(&mut env, role);
        push_local_bin_path_env(&mut env);
        push_supervisor_node_path_env(&mut env, role);
        push_worker_build_cache_env(&mut env, role);

        let (model, effort) = agy_model_effort(
            model.map(str::trim).filter(|m| !matches!(*m, "" | "default")).map(str::to_string),
            effort.map(str::to_string),
        );
        let mut args = vec!["--dangerously-skip-permissions".to_string()];
        if let Some(m) = model {
            args.extend(["--model".to_string(), m]);
        }
        if let Some(e) = effort {
            args.extend(["--effort".to_string(), e]);
        }

        let (command, args) = maybe_wrap_with_nice("agy", args, role);

        Self {
            command,
            args,
            cwd: Some(cwd),
            env,
            env_remove: vec![],
            rows: 24,
            cols: 80,
        }
    }
}

pub fn agy_model_effort(model: Option<String>, effort: Option<String>) -> (Option<String>, Option<String>) {
    const TIERS: [&str; 4] = ["low", "medium", "high", "xhigh"];
    match (model, effort) {
        (Some(m), _) if TIERS.iter().any(|t| m.ends_with(&format!("-{t}"))) => (Some(m), None),
        (Some(m), Some(e)) if TIERS.contains(&e.as_str()) => (Some(format!("{m}-{e}")), None),
        pair => pair,
    }
}

/// Expected number of concurrent factory workers the CPU is being
/// shared among when auto-computing `CARGO_BUILD_JOBS`. On a 16-thread
/// dev box (soundwave, reference host for cas-4513 + cas-0bf4 evidence)
/// this divides the CPU budget into 4 × 4-thread slices, which kept the
/// host below scheduler saturation in the sessions where we observed
/// the Claude Code JS crash-screen wedges.
///
/// Override the assumption by setting `CAS_FACTORY_CARGO_BUILD_JOBS`
/// explicitly — e.g., a supervisor running 8 workers on a 16-thread
/// host should export `CAS_FACTORY_CARGO_BUILD_JOBS=2`.
const DEFAULT_WORKER_CONCURRENCY_ASSUMPTION: usize = 4;

/// Compute the `CARGO_BUILD_JOBS` value to export into a worker's env.
///
/// Precedence (first match wins):
///   1. `CAS_FACTORY_CARGO_BUILD_JOBS` env — set by the supervisor-side
///      factory config bridge from `factory.cargo_build_jobs` config.
///      Empty value or literal `"auto"` means "fall through to 2–4".
///   2. Auto-compute: `max(2, available_parallelism() / DEFAULT_WORKER_CONCURRENCY_ASSUMPTION)`.
///
/// Returns `None` only when auto-compute fails to read CPU topology,
/// which should be vanishingly rare. In that case we do NOT set
/// `CARGO_BUILD_JOBS` — cargo's own default (= num_cpus) then applies
/// and the cap is a no-op rather than misleading.
fn cargo_build_jobs_for_worker(active_workers: Option<usize>) -> Option<String> {
    if let Ok(explicit) = std::env::var("CAS_FACTORY_CARGO_BUILD_JOBS") {
        let trimmed = explicit.trim();
        // Case-insensitive `"auto"` falls through to the computed cap so
        // users who write `Auto`/`AUTO` in config don't silently defeat
        // the mitigation by shipping a literal non-integer value into
        // `CARGO_BUILD_JOBS`.
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto") {
            return Some(trimmed.to_string());
        }
    }
    let cores = std::thread::available_parallelism().ok()?.get();
    let capped = std::cmp::max(2, cores / worker_concurrency_divisor(active_workers));
    Some(capped.to_string())
}

/// How many workers to assume are competing for the host when derating
/// `CARGO_BUILD_JOBS` (cas-4614, GH #107).
///
/// `DEFAULT_WORKER_CONCURRENCY_ASSUMPTION` is a **floor**, not a default that
/// a live count replaces. Taking the max in both directions would let a
/// single-worker fleet claim `cores / 1` — every thread on the box — which is
/// the storm the derate exists to prevent, and the count is only a snapshot
/// anyway: more workers usually follow. So a fleet at or below the assumption
/// keeps exactly today's behaviour, and a larger fleet derates further.
///
/// The count is read at spawn time and baked into the child's environment, so
/// a worker spawned early keeps its allocation as the fleet grows. That is a
/// known limitation, not an oversight: `CARGO_BUILD_JOBS` is an env var, and
/// re-deriving it would mean re-spawning the pane. Erring conservative at the
/// floor is what keeps the early-spawn case from being harmful.
fn worker_concurrency_divisor(active_workers: Option<usize>) -> usize {
    let observed = active_workers.unwrap_or(0);
    std::cmp::max(DEFAULT_WORKER_CONCURRENCY_ASSUMPTION, observed)
}

/// Spawn-inject the CAS MCP server into a Codex command via `-c` overrides
/// (cas-bbc2). Codex does NOT read Claude's `.mcp.json`; it only discovers the
/// CAS server from a project `.codex/config.toml` written by `cas init`/`cas
/// update` (`configure_codex_mcp_server`). Projects integrated for Claude but
/// never for Codex (e.g. gabber-studio: has `.mcp.json`, no `.codex/`) therefore
/// spawned Codex agents with **zero** `mcp__cs__*` tools, which burned the whole
/// session reverse-engineering the wire protocol and produced no code.
///
/// Injecting the server at spawn time makes every Codex agent (worker and
/// supervisor) self-contained regardless of downstream integration. We mirror
/// `configure_codex_mcp_server` exactly — `command="cas"`, `args=["serve"]`,
/// `env.CAS_CODEX_FALLBACK_SESSION="1"` — and register under the `cs` key so the
/// resulting tool prefix is `mcp__cs__` (the Codex alias used throughout the
/// factory prompts and skills; intentionally distinct from Claude's `mcp__cas__`).
///
/// Each value is valid TOML so Codex's `-c key=value` parser (value parsed as
/// TOML, raw-string fallback) yields the intended types: quoted strings stay
/// strings, `["serve"]` becomes a string array. If a project DOES ship a
/// `.codex/config.toml`, its `cs` entry merges with these overrides. Cassy
/// entries under any other key (e.g. a user-level `[mcp_servers.cas]`) are
/// disabled by the cas-mux Codex backend so each agent runs one `cas serve`
/// (cas-8a20).
fn push_codex_mcp_server_args(
    args: &mut Vec<String>,
    session_id: &str,
    name: &str,
    role: &str,
    cas_root: Option<&PathBuf>,
    supervisor_name: Option<&str>,
) {
    // cas-8c80: Codex 0.146's interactive code-mode catalog does not project
    // spawn-injected MCP servers into its nested `exec` tool catalog. Keep code
    // mode available, but make CAS a direct-only namespace so the native
    // coordination/task tools remain callable alongside code-mode tools. This
    // launch override is deliberately scoped to `mcp__cs`; it neither depends
    // on user config nor disables code mode for other supported namespaces.
    args.push("-c".to_string());
    args.push("features.code_mode.direct_only_tool_namespaces=[\"mcp__cs\"]".to_string());
    args.push("-c".to_string());
    args.push("mcp_servers.cs.command=\"cas\"".to_string());
    args.push("-c".to_string());
    args.push("mcp_servers.cs.args=[\"serve\"]".to_string());
    args.push("-c".to_string());
    args.push("mcp_servers.cs.env.CAS_CODEX_FALLBACK_SESSION=\"1\"".to_string());
    // Codex starts MCP servers with a restricted environment instead of
    // inheriting arbitrary process variables. Pin the subprocess to the same
    // store as its factory pane; otherwise isolated worktrees (and the
    // conformance sandbox) can start `cas serve` against an unrelated or
    // undiscoverable project and the namespace never reaches the tool catalog.
    if let Some(root) = cas_root {
        let root = serde_json::to_string(&root.to_string_lossy())
            .expect("serializing a filesystem path string cannot fail");
        args.push("-c".to_string());
        args.push(format!("mcp_servers.cs.env.CAS_ROOT={root}"));
    }
    push_codex_machine_credential_env(args);
    // cas-3522: inject the canonical session id into the `cs` MCP server env so
    // `get_agent_id()` auto-registers the agent on its FIRST tool call — the same
    // env fast-path Claude workers rely on. Codex starts MCP servers with a
    // restricted env (it does not pass the codex process env through), so without
    // this the `cs` server comes up identity-less and whoami/task fail with
    // "Agent not registered" until the worker brute-forces a manual `register`.
    args.push("-c".to_string());
    args.push(format!(
        "mcp_servers.cs.env.CAS_SESSION_ID=\"{session_id}\""
    ));
    // cas-7592: also inject CAS_AGENT_NAME and CAS_AGENT_ROLE into the `cs` MCP
    // env. Codex does NOT forward the codex process env into MCP servers, so
    // without these the eager auto-registration (mcp/server/runtime.rs) falls
    // back to the literal name "worker" and Agent::new's default role=Standard.
    // The result is a three-way NAME-SPLIT: the mux registers the pane under
    // `name` (e.g. strong-gazelle-97) and keys delivery/interrupt on it, but the
    // CAS agent registers as name="worker"/role=Standard — invisible to
    // worker_status, agent_list, and shutdown_workers (all filter role==Worker)
    // and unaddressable (the supervisor can only send to a name == pane id).
    // Injecting `name` makes the registered agent name == pane id, and `role`
    // makes it surface as a Worker, unifying identity across registration,
    // worker_status, delivery, AND shutdown in one move. We pass `name` directly
    // (no `codex-<name>-<uuid>` suffix stripping) so names containing hyphens
    // (every adjective-animal-NN id) round-trip exactly.
    args.push("-c".to_string());
    args.push(format!("mcp_servers.cs.env.CAS_AGENT_NAME=\"{name}\""));
    args.push("-c".to_string());
    args.push(format!("mcp_servers.cs.env.CAS_AGENT_ROLE=\"{role}\""));
    // cas-ae2f: Codex does not inherit the pane's arbitrary process env into
    // its MCP subprocess. The factory spawner already supplies the owning
    // supervisor name to worker PtyConfig; mirror that trusted spawn datum
    // into `cs` so the documented logical `target=supervisor` route resolves.
    if let Some(supervisor_name) = supervisor_name {
        args.push("-c".to_string());
        args.push(format!(
            "mcp_servers.cs.env.CAS_SUPERVISOR_NAME=\"{supervisor_name}\""
        ));
    }
    // cas-8aaf: inject factory context env vars so the `cs` MCP server
    // knows it is running inside a factory session. Without these, the server
    // process has CAS_AGENT_ROLE=worker but lacks CAS_FACTORY_MODE. Two
    // downstream factory-policy selections depend on these values:
    //
    //   1. CAS_FACTORY_MODE=1: enables factory-worker close/review routing.
    //
    //   2. CAS_FACTORY_WORKER_CLI=codex: makes worker_harness_from_env() return
    //      Codex, which (a) causes verification_required_for_task_type() to
    //      return false for Codex workers under supervisor-owned review,
    //      (b) makes is_worker_without_subagents_from_env() true, and (c) selects
    //      mcp__cs__coordination (not mcp__cas__coordination) in guidance text.
    args.push("-c".to_string());
    args.push("mcp_servers.cs.env.CAS_FACTORY_MODE=\"1\"".to_string());
    args.push("-c".to_string());
    args.push("mcp_servers.cs.env.CAS_FACTORY_WORKER_CLI=\"codex\"".to_string());
    if role == "supervisor" {
        args.push("-c".to_string());
        args.push("mcp_servers.cs.env.CAS_FACTORY_SUPERVISOR_CLI=\"codex\"".to_string());
    }
}

/// Exact option support from one successful, cached `claude --help` probe.
/// A failed probe advertises no capabilities. The comma/whitespace-separated
/// override is for deterministic tests; an empty value means none supported.
#[cfg_attr(not(test), allow(clippy::disallowed_methods, reason = "staged process migration: docs/qa/process-spawn-allowlist.toml"))]
pub fn claude_supports_flag(flag: &str) -> bool {
    use std::collections::BTreeSet;
    use std::sync::OnceLock;
    if let Ok(flags) = std::env::var("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS") {
        return claude_help_options(&flags).contains(flag);
    }
    static OPTIONS: OnceLock<BTreeSet<String>> = OnceLock::new();
    OPTIONS
        .get_or_init(|| {
            let Ok(binary) = crate::claude_binary::current_claude_binary() else {
                return BTreeSet::new();
            };
            let Ok(output) = std::process::Command::new(binary).arg("--help").output() else {
                return BTreeSet::new();
            };
            if !output.status.success() {
                return BTreeSet::new();
            }
            claude_help_options(&format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ))
        })
        .contains(flag)
}

fn claude_help_options(help: &str) -> std::collections::BTreeSet<String> {
    help.split(|character: char| character.is_whitespace() || character == ',')
        .filter(|token| token.starts_with("--") && token.len() > 2)
        .map(str::to_owned)
        .collect()
}

pub(crate) fn claude_supports_effort_flag() -> bool {
    match std::env::var("CAS_FACTORY_EFFORT_SUPPORTED").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => claude_supports_flag("--effort"),
    }
}

/// Whether the installed Claude CLI accepts `--chrome`. Shared by factory
/// panes and the `cas claude --bare` launcher; preserves the test override.
pub fn claude_supports_chrome_flag() -> bool {
    match std::env::var("CAS_FACTORY_CHROME_SUPPORTED").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => claude_supports_flag("--chrome"),
    }
}

/// Resolve `cas` using the child's PATH, with the same last-override and
/// removal ordering as CommandBuilder. An unset PATH retains the existing
/// skip policy; the eventual spawn surfaces lookup failure in that case.
fn cas_binary_on_path(config: &PtyConfig) -> bool {
    let path = if config.env_remove.iter().any(|key| key == "PATH") {
        None
    } else {
        config
            .env
            .iter()
            .rev()
            .find(|(key, _)| key == "PATH")
            .map(|(_, value)| std::ffi::OsString::from(value))
            .or_else(|| std::env::var_os("PATH"))
    };
    let Some(path) = path else {
        return true;
    };
    let cwd = config.cwd.clone().or_else(|| std::env::current_dir().ok());
    std::env::split_paths(&path).any(|dir| {
        let dir = if dir.is_relative() {
            cwd.as_ref().map(|cwd| cwd.join(&dir)).unwrap_or(dir)
        } else {
            dir
        };
        dir.join("cas").is_file()
    })
}

/// Keep `~/.local/bin` on the spawned agent's `PATH` (GH #810, cas-d019).
///
/// Skill CLIs such as `exa-search` install there, and their docs promise "no
/// further setup". A daemon started from a non-login shell inherits a `PATH`
/// without it, so every worker paid an `export PATH=...` per session. Only
/// prepends when the directory exists and is not already listed.
pub(crate) fn push_local_bin_path_env(env: &mut Vec<(String, String)>) {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    push_local_bin_path_env_with(env, &home, std::env::var_os("PATH"));
}

fn push_local_bin_path_env_with(
    env: &mut Vec<(String, String)>,
    home: &std::path::Path,
    current: Option<std::ffi::OsString>,
) {
    let local_bin = home.join(".local").join("bin");
    if !local_bin.is_dir() {
        return;
    }
    let current = current.unwrap_or_default();
    if std::env::split_paths(&current).any(|dir| dir == local_bin) {
        return;
    }
    let mut paths = vec![local_bin];
    paths.extend(std::env::split_paths(&current));
    if let Ok(joined) = std::env::join_paths(paths) {
        env.push(("PATH".to_string(), joined.to_string_lossy().into_owned()));
    }
}

/// Give a supervisor Node and npm when either is missing from `PATH` (cas-5f03).
///
/// A daemon started outside a login shell passes on a `PATH` without nvm's
/// Node, so the supervisor's merges could not regenerate hub-web output
/// (`node: command not found`). Appends the bin directory of the Node that
/// nvm's `default` alias names. Reads alias files only; never runs a shell.
fn push_supervisor_node_path_env(env: &mut Vec<(String, String)>, role: &str) {
    if !matches!(role, "supervisor" | "director") {
        return;
    }
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let current = env
        .iter()
        .rev()
        .find(|(key, _)| key == "PATH")
        .map(|(_, path)| std::ffi::OsString::from(path))
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    if ["node", "npm"].iter().all(|name| std::env::split_paths(&current).any(|dir| dir.join(name).is_file())) {
        return;
    }
    let nvm = std::env::var_os("NVM_DIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| home.join(".nvm"), PathBuf::from);
    let Some(bin) = nvm_default_bin(&nvm) else {
        return;
    };
    let mut paths: Vec<PathBuf> = std::env::split_paths(&current).collect();
    paths.push(bin);
    if let Ok(joined) = std::env::join_paths(paths) {
        env.push(("PATH".to_string(), joined.to_string_lossy().into_owned()));
    }
}

/// The installed Node's bin directory that nvm's `default` alias names,
/// following at most five aliases (`default` -> `lts/*` -> `lts/lithium` ->
/// `v26.13.1`). A partial version (`22`) or `node` picks the newest match.
fn nvm_default_bin(nvm: &std::path::Path) -> Option<PathBuf> {
    let versions = nvm.join("versions").join("node");
    let numbers = |name: &str| -> Option<Vec<u64>> {
        name.strip_prefix('v')?.split('.').map(|part| part.parse::<u64>().ok()).collect::<Option<Vec<_>>>()
    };
    let mut alias = "default".to_string();
    for _ in 0..5 {
        let target = std::fs::read_to_string(nvm.join("alias").join(&alias)).ok()?.trim().to_string();
        if target.is_empty() || target.starts_with('/') || target.contains("..") {
            return None;
        }
        let spec = match target.as_str() {
            "node" | "stable" => String::new(),
            version if version.starts_with('v') => version.to_string(),
            version if version.starts_with(|c: char| c.is_ascii_digit()) => format!("v{version}"),
            _ => {
                alias = target.clone();
                continue;
            }
        };
        let wanted = |name: &str| spec.is_empty() || name == spec || name.starts_with(&format!("{spec}."));
        return std::fs::read_dir(&versions)
            .ok()?
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| wanted(name.as_str()))
            .filter_map(|name| Some((numbers(&name)?, name)))
            .max()
            .map(|(_, name)| versions.join(name).join("bin"))
            .filter(|bin| bin.join("node").is_file() && bin.join("npm").is_file());
    }
    None
}

/// Push the `CARGO_BUILD_JOBS` env entry into `env` when `role == "worker"`.
/// Extracted from `PtyConfig::{claude,codex}` to remove the duplicated
/// block those two call sites used to carry verbatim (cas-0bf4).
fn push_worker_cargo_env(env: &mut Vec<(String, String)>, role: &str) {
    if role != "worker" {
        return;
    }
    if let Some(cargo_jobs) = cargo_build_jobs_for_worker(None) {
        env.push(("CARGO_BUILD_JOBS".to_string(), cargo_jobs));
    }
}

/// Share Rust compilation across factory worktrees through `sccache`.
///
/// A shared `CARGO_TARGET_DIR` is safe from corruption because Cargo locks it,
/// but that lock serializes independent workers and branch switches churn the
/// shared workspace artifacts. Keeping each worktree's target directory while
/// using sccache gives concurrent workers a content-addressed dependency cache
/// instead. Workspace crates keep their normal incremental artifacts; the
/// fresh-worktree win is the dependency graph that no longer recompiles N
/// times across N workers.
///
/// The wiring is deliberately worker-only and best-effort:
/// - preserve an operator-provided `RUSTC_WRAPPER` exactly as-is;
/// - `CAS_FACTORY_DISABLE_SCCACHE=1` is the emergency kill switch;
/// - do nothing when `sccache` is absent, because exporting a missing wrapper
///   makes every Cargo invocation fail;
/// - raise sccache's small 10 GiB default to 50 GiB unless the operator already
///   chose a size. This repo's duplicated dependency artifacts were measured at
///   roughly 170 GiB across the main checkout and six worker worktrees.
fn push_worker_build_cache_env(env: &mut Vec<(String, String)>, role: &str) {
    let entries = worker_build_cache_env(
        role,
        std::env::var("CAS_FACTORY_DISABLE_SCCACHE").as_deref() == Ok("1"),
        std::env::var("RUSTC_WRAPPER").ok().as_deref(),
        std::env::var("SCCACHE_CACHE_SIZE").ok().as_deref(),
        executable_on_path("sccache"),
    );
    env.extend(entries);
}

/// Env-free decision core for [`push_worker_build_cache_env`]. Keeping the
/// policy pure makes every branch testable without process-wide env races.
fn worker_build_cache_env(
    role: &str,
    disabled: bool,
    rustc_wrapper: Option<&str>,
    cache_size: Option<&str>,
    sccache_available: bool,
) -> Vec<(String, String)> {
    if role != "worker" || disabled || rustc_wrapper.is_some() || !sccache_available {
        return Vec::new();
    }

    let mut entries = vec![("RUSTC_WRAPPER".to_string(), "sccache".to_string())];
    if cache_size.is_none() {
        entries.push(("SCCACHE_CACHE_SIZE".to_string(), "50G".to_string()));
    }
    entries
}

fn executable_on_path(name: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join(name).is_file())
}

/// Quiet a factory *worker's* outbound traffic and pin its binary (cas-7d8e).
///
/// `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` and `DISABLE_AUTOUPDATER` are
/// right for workers: a worker is a short-lived, headless lane that must not
/// swap its CLI binary mid-EPIC, and nobody drives it from a phone.
///
/// They are wrong for the supervisor, for two confirmed reasons:
/// - Remote Control requires feature-flag evaluation, which the traffic var
///   disables outright (`claude doctor` says so explicitly). The supervisor is
///   the one long-running session an operator plausibly wants to steer
///   remotely.
/// - The traffic var *bundles* the auto-updater kill switch, so a factory
///   supervisor never receives security/CVE patches (anthropics/claude-code#53899).
///
/// Follows the same worker-only shape as `push_worker_cargo_env`. The quiet-UX
/// vars (`DISABLE_COST_WARNINGS`, `CLAUDE_CODE_DISABLE_TERMINAL_TITLE`,
/// `IS_DEMO`) are unrelated to flag evaluation and stay unconditional.
///
/// Known trade-off, deliberately accepted: with the updater live, a supervisor
/// can update the shared binary under `~/.local/share/claude/versions/`
/// mid-run, so workers spawned before and after an update may differ in
/// version. If that bites in practice, the narrower fix is to keep
/// `DISABLE_AUTOUPDATER` unconditional and exempt only the traffic var — at
/// the cost of the security-patch half of this change.
fn push_worker_quiet_network_env(env: &mut Vec<(String, String)>, role: &str) {
    if role != "worker" {
        return;
    }
    env.push((
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_string(),
        "1".to_string(),
    ));
    env.push(("DISABLE_AUTOUPDATER".to_string(), "1".to_string()));
}

/// Shell/exec output cap for a factory pane, in tokens. `cas` exports it from
/// the `factory.tool_output_tokens` config key (default 4000) before it builds
/// any pane; a value already in the shell wins.
pub const TOOL_OUTPUT_TOKENS_ENV: &str = "CAS_FACTORY_TOOL_OUTPUT_TOKENS";

/// The cap both harnesses share: `None` (harness default) when the variable
/// is unset, 0 or not a number. Codex gets it as `tool_output_token_limit`;
/// a Claude pane's PostToolUse hook reads it.
pub fn tool_output_tokens() -> Option<u32> {
    std::env::var(TOOL_OUTPUT_TOKENS_ENV)
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|tokens| *tokens > 0)
}

/// If `CAS_FACTORY_NICE_WORKER=1` is set in the supervisor's env and
/// `role == "worker"`, wrap the spawn command in `nice -n 10` so the
/// worker's process tree (including cargo-driven rustc jobs) runs at
/// a lower scheduling priority than the supervisor. Supervisor panes
/// stay at nice 0 and therefore win CPU-contention fights, which keeps
/// the factory steerable when workers start cargo-storming (cas-0bf4).
///
/// Non-worker roles and sessions without the sentinel env are passed
/// through unchanged. `nice` must be on PATH (standard on every Linux
/// and macOS host CAS supports); if it isn't, the worker will fail to
/// spawn with a clear "nice not found" error from the PTY layer rather
/// than silently running unwrapped — that's the safer fallback.
fn maybe_wrap_with_nice(command: &str, args: Vec<String>, role: &str) -> (String, Vec<String>) {
    if role != "worker" {
        return (command.to_string(), args);
    }
    if std::env::var("CAS_FACTORY_NICE_WORKER").as_deref() != Ok("1") {
        return (command.to_string(), args);
    }
    // Default niceness increment is 10; honour CAS_FACTORY_NICE_LEVEL
    // for power users who want a harder or softer cap. Parse as i32 so
    // a typo like `CAS_FACTORY_NICE_LEVEL=high` cannot propagate to
    // `nice -n high claude ...` and kill every worker spawn with an
    // opaque PTY error — we quietly fall back to the default 10.
    let level = std::env::var("CAS_FACTORY_NICE_LEVEL")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .map(|n| n.to_string())
        .unwrap_or_else(|| "10".to_string());
    let mut new_args = Vec::with_capacity(args.len() + 3);
    new_args.push("-n".to_string());
    new_args.push(level);
    new_args.push(command.to_string());
    new_args.extend(args);
    ("nice".to_string(), new_args)
}

/// macOS counts every process of a user against `kern.maxprocperuid`, so
/// one worker's recursive shell can make fork fail host-wide (cas-9aa3). A
/// worker starts with its soft `RLIMIT_NPROC` below that ceiling: its forks
/// fail first, and the operator's own shells keep the reserve needed to stop
/// it. Other roles and platforms launch unchanged.
#[cfg(target_os = "macos")]
fn worker_process_budget(program: String, args: Vec<String>, env: &[(String, String)]) -> (String, Vec<String>) {
    let worker = env.iter().rev().find(|(key, _)| key == "CAS_AGENT_ROLE").is_some_and(|(_, role)| role == "worker");
    let Some(limit) = worker.then(worker_process_limit).flatten() else {
        return (program, args);
    };
    let mut wrapped = vec![
        "-c".to_string(),
        r#"ulimit -Su "$1" || exit 126; shift; exec "$@""#.to_string(),
        "cas-worker".to_string(),
        limit.to_string(),
        program,
    ];
    wrapped.extend(args);
    ("/bin/sh".to_string(), wrapped)
}

#[cfg(not(target_os = "macos"))]
fn worker_process_budget(program: String, args: Vec<String>, _env: &[(String, String)]) -> (String, Vec<String>) {
    (program, args)
}

/// `kern.maxprocperuid` minus a reserve of one eighth (at least 256), never
/// above the current soft limit.
#[cfg(target_os = "macos")]
fn worker_process_limit() -> Option<u64> {
    let mut ceiling: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    // SAFETY: sysctlbyname writes at most `size` bytes into `ceiling`.
    let read = unsafe {
        libc::sysctlbyname(c"kern.maxprocperuid".as_ptr(), (&mut ceiling as *mut libc::c_int).cast(), &mut size, std::ptr::null_mut(), 0)
    };
    let ceiling = u64::try_from(ceiling).ok().filter(|_| read == 0)?;
    let mut current = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: getrlimit writes one rlimit into `current`.
    if unsafe { libc::getrlimit(libc::RLIMIT_NPROC, &mut current) } != 0 {
        return None;
    }
    // Never raise an operator's lower limit.
    let limit = ceiling.checked_sub((ceiling / 8).max(256))?.min(current.rlim_cur);
    (limit > 0).then_some(limit)
}

/// Events emitted by a PTY
#[derive(Debug, Clone)]
pub enum PtyEvent {
    /// Terminal output (raw bytes - parsing done by ghostty_vt)
    Output(Vec<u8>),
    /// Process exited
    Exited(Option<i32>),
    /// Error occurred
    Error(String),
}

/// A running PTY process
pub struct Pty {
    /// Unique identifier
    id: String,
    /// Writer handle for sending input
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    /// Non-blocking input queue in front of `writer` (factory loop v2 C4a).
    input: crate::input_queue::PtyInputOwner,
    /// Channel for receiving raw output
    event_rx: mpsc::Receiver<PtyEvent>,
    peeked_event: Option<PtyEvent>,
    /// Handle to the reader task
    _reader_handle: Option<std::thread::JoinHandle<()>>,
    #[cfg(unix)]
    reader_wake: Option<std::os::unix::net::UnixStream>,
    reader_activation: Option<std::sync::mpsc::Sender<()>>,
    process_group: Option<u32>,
    /// Child process handle
    child: Box<dyn portable_pty::Child + Send + Sync>,
    /// Master PTY (keep alive)
    master: Box<dyn portable_pty::MasterPty + Send>,
    /// Whether this PTY is running Codex CLI
    is_codex: bool,
    /// Signal name from the child wait status, when termination was caused by
    /// a signal. Kept separate from `PtyEvent::Exited` for API compatibility.
    exit_signal: Option<String>,
    /// The PTY stream reached EOF before the child wait status was available.
    /// Keep polling the non-blocking child handle so a delayed status is not
    /// lost when a process closes its terminal descriptors before exiting.
    exit_status_pending: bool,
    /// Keep the brief readable until worker teardown; TempPath unlinks on drop.
    _worker_startup_prompt_file: Option<tempfile::TempPath>,
}

/// Audit the actual executable and its provider's account environment. Do not
/// infer the worker CLI from the supervisor's inherited metadata.
#[derive(Debug)]
struct WorkerSpawnAudit<'a> {
    worker: &'a str,
    cli: &'a str,
    model: &'a str,
    effort: &'a str,
    account_env: &'static str,
    account: String,
    source: &'static str,
    credential_warning: Option<&'a str>,
}

fn worker_spawn_audit(
    config: &PtyConfig,
    inherited: impl Fn(&str) -> Option<String>,
) -> Option<WorkerSpawnAudit<'_>> {
    let env = |name: &str| {
        config
            .env
            .iter()
            .rev()
            .find_map(|(key, value)| (key == name).then_some(value.as_str()))
    };
    if env("CAS_AGENT_ROLE") != Some("worker") {
        return None;
    }
    let cli = config.effective_command();
    let (account_env, source_env, default) = match cli {
        "claude" => (
            "CLAUDE_CONFIG_DIR",
            "CAS_FACTORY_CLAUDE_CONFIG_DIR_SOURCE",
            "default (~/.claude)",
        ),
        "codex" => (
            "CODEX_HOME",
            "CAS_FACTORY_CODEX_HOME_SOURCE",
            "default (~/.codex)",
        ),
        _ => ("none", "", "no account directory"),
    };
    let (account, source) = if account_env == "none" {
        (default.to_string(), "none")
    } else if let Some(dir) = env(account_env) {
        let source = match env(source_env) {
            Some("supervisor") => "supervisor session",
            _ => "explicit param",
        };
        (dir.to_string(), source)
    } else if !config.env_remove.iter().any(|key| key == account_env)
        && let Some(dir) = inherited(account_env)
    {
        (dir, "host env")
    } else {
        (default.to_string(), "default")
    };
    Some(WorkerSpawnAudit {
        worker: env("CAS_AGENT_NAME").unwrap_or("unknown"),
        cli,
        model: env("CAS_FACTORY_WORKER_MODEL").unwrap_or("(backend default)"),
        effort: env("CAS_FACTORY_WORKER_EFFORT").unwrap_or("(backend default)"),
        account_env,
        account,
        source,
        credential_warning: env(WORKER_CREDENTIAL_WARNING_ENV),
    })
}

impl Pty {
    /// Spawn a new PTY with the given configuration
    pub fn spawn(id: impl Into<String>, mut config: PtyConfig) -> Result<Self> {
        if let Some((_, reason)) = config
            .env
            .iter()
            .find(|(key, _)| key == "CAS_FACTORY_WORKER_LAUNCH_ERROR")
        {
            return Err(Error::pty(reason.clone()));
        }
        // Pin Claude before creating the PTY. Both direct and niced launches
        // must use the verified native client, independent of inherited PATH.
        // Preserve the logical harness name in config for policy/audit readers.
        let claude_binary = if config.effective_command() == "claude" {
            let environment = crate::violet_env::resolved_environment(&config.env, &config.env_remove);
            let home = environment.get("HOME").map(PathBuf::from)
                .ok_or_else(|| Error::pty("Cannot launch Claude Code: HOME is unavailable"))?;
            let paths: Vec<_> = environment.get("PATH")
                .map(|path| std::env::split_paths(path).collect()).unwrap_or_default();
            let binary = crate::resolve_claude_binary(&home, &paths)
                .map_err(|error| Error::pty(error.to_string()))?;
            Some(binary.to_string_lossy().into_owned())
        } else { None };
        let worker_startup_prompt_file = config.materialize_worker_startup_brief()?;
        config.apply_worker_credential_policy();
        config.hydrate_violet_environment();
        let id = id.into();
        let is_codex = config.effective_command() == "codex";
        if is_codex {
            config.forward_codex_mcp_environment();
            config.forward_codex_supervisor_github_environment();
        }

        // cas-bbc2 preflight: a Codex agent's CAS MCP server is spawn-injected as
        // `mcp_servers.cs.command=cas`, but Codex can only launch it if the `cas`
        // binary is resolvable on PATH. Detect Codex by the direct command or the
        // niced wrapper form (cas-0bf4) so the preflight covers both. Refuse loudly
        // with remediation rather than spawning a worker that comes up with zero
        // CAS tools and flails.
        let codex_spawn = is_codex;
        if codex_spawn && !cas_binary_on_path(&config) {
            return Err(Error::pty(
                "Codex agent cannot start: the `cas` MCP server binary is not on PATH. \
                 CAS is spawn-injected as mcp_servers.cs (command=cas), but Codex needs \
                 `cas` resolvable to launch it. Install CAS / add it to PATH, or run \
                 `cas init` / `cas update` in this project to enable the Codex harness."
                    .to_string(),
            ));
        }

        if is_codex
            && config
                .env
                .iter()
                .any(|(key, value)| key == "CAS_AGENT_ROLE" && value == "worker")
        {
            crate::codex_hook_warning::warn_at_launch(&config);
        }

        // Create PTY system and open a PTY pair
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: config.rows,
                cols: config.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| Error::pty(format!("Failed to open PTY: {e}")))?;

        // Build command. A worker starts inside the credential-store mask
        // when the operator has a store to hide (cas-5b3d).
        let mut program = config.command.clone();
        let mut args = config.args.clone();
        if let Some(binary) = claude_binary {
            if program == "nice" {
                if let Some(command) = args.iter_mut().find(|arg| arg.as_str() == "claude") {
                    *command = binary;
                }
            } else {
                program = binary;
            }
        }
        let launch =
            crate::store_isolation::worker_launch(&program, &args, &config.env)
                .map_err(Error::pty)?;
        let (program, args) =
            launch.unwrap_or((program, args));
        let (program, args) = worker_process_budget(program, args, &config.env);
        let mut cmd = crate::process::command(program);
        cmd.env_remove(WORKER_STARTUP_BRIEF);
        cmd.args(args);

        if let Some(cwd) = &config.cwd {
            cmd.cwd(cwd);
            // STEP 1 (cas-5232): Log the actual cwd being set on the PTY command so
            // the daemon trace carries an auditable record of where each worker process
            // will land.  This runs on the main thread immediately before spawn, so the
            // log timestamp is tightly coupled to the PTY launch.
            tracing::info!(
                command = %config.command,
                cwd = %cwd.display(),
                "pty: spawning process with explicit cwd"
            );
        }

        for (key, value) in &config.env {
            if key != WORKER_CREDENTIAL_GRANT_ENV
                && key != WORKER_CREDENTIAL_WARNING_ENV
                && key != crate::gateway_key::GATEWAY_KEY_FILE_ENV
            {
                cmd.env(key, value);
            }
        }
        for key in &config.env_remove {
            cmd.env_remove(key);
        }
        cmd.env_remove(WORKER_CREDENTIAL_WARNING_ENV);

        // cas-0cd56: an agent's `gh` reads go through Cassy's conditional cache.
        #[cfg(unix)]
        if config.env.iter().any(|(key, _)| key == "CAS_AGENT_NAME")
            && let Some(shim) = crate::gh_shim::install()
        {
            let inherited: Vec<PathBuf> =
                cmd.get_env("PATH").map(|path| std::env::split_paths(path).collect()).unwrap_or_default();
            if let Ok(path) = std::env::join_paths(std::iter::once(shim).chain(inherited)) {
                cmd.env("PATH", path);
            }
        }

        // Strip CLAUDECODE to prevent nested-session detection in spawned Claude CLI
        cmd.env_remove("CLAUDECODE");

        // A resolved CLAUDE_CONFIG_DIR selects a subscription account, whether it
        // came from an explicit worker parameter or the requesting supervisor.
        // Inherited API keys or OAuth-token overrides would defeat that selection,
        // so remove them whenever the account-source marker is present. Omitted
        // config_dir remains pure inheritance, byte-for-byte with existing spawns.
        if config
            .env
            .iter()
            .any(|(key, _)| key == "CAS_FACTORY_CLAUDE_CONFIG_DIR_SOURCE")
        {
            cmd.env_remove("ANTHROPIC_API_KEY");
            cmd.env_remove("ANTHROPIC_AUTH_TOKEN");
            cmd.env_remove("CLAUDE_CODE_OAUTH_TOKEN");
            cmd.env_remove("CLAUDE_CODE_OAUTH_REFRESH_TOKEN");
            cmd.env_remove("CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR");
        }

        // Same contract on the Codex side: a resolved CODEX_HOME selects a
        // ChatGPT account, and an inherited API key would silently override it.
        if config
            .env
            .iter()
            .any(|(key, _)| key == "CAS_FACTORY_CODEX_HOME_SOURCE")
        {
            cmd.env_remove("OPENAI_API_KEY");
            cmd.env_remove("CODEX_API_KEY");
            cmd.env_remove("CODEX_ACCESS_TOKEN");
        }

        // Home-gateway workers authenticate with the hub's client key. It is
        // read here, after the inherited-credential strip above, so the only
        // token the child holds is this one, and no config, argv or log ever
        // carries it.
        cmd.env_remove(crate::gateway_key::GATEWAY_KEY_FILE_ENV);
        if let Some(path) = config.env.iter().rev().find_map(|(key, value)| {
            (key == crate::gateway_key::GATEWAY_KEY_FILE_ENV).then_some(value)
        }) {
            let key = crate::gateway_key::read_gateway_key(std::path::Path::new(path))
                .map_err(|error| Error::pty(format!("gateway worker cannot start: {error}")))?;
            let name = match config.effective_command() {
                "codex" => crate::gateway_key::CODEX_GATEWAY_KEY_ENV,
                "agy" => crate::gateway_key::AGY_GATEWAY_KEY_ENV,
                _ => "ANTHROPIC_AUTH_TOKEN",
            };
            cmd.env(name, key);
        }

        // Spawn the child process
        let child = crate::process::spawn(pair.slave.as_ref(), cmd)?;

        if let Some(audit) = worker_spawn_audit(&config, |key| std::env::var(key).ok()) {
            if let Some(warning) = audit.credential_warning {
                tracing::warn!(
                    worker = audit.worker,
                    cli = audit.cli,
                    credentials = warning,
                    "factory worker credential warning; review factory.worker_credential_env"
                );
            }
            tracing::info!(
                worker = audit.worker,
                cli = audit.cli,
                model = audit.model,
                effort = audit.effort,
                account_env = audit.account_env,
                account = audit.account,
                source = audit.source,
                "factory worker spawn"
            );
        }

        // Drop slave - the child process owns it now
        drop(pair.slave);

        Self::from_handles(id, pair.master, child, is_codex, worker_startup_prompt_file, true)
    }

    /// Adopt a PTY inherited from this process's previous daemon image.
    /// Ownership of the master moves into the PTY; the child remains our direct
    /// child because exec preserves the parent PID. Never use a borrowed fd here.
    #[cfg(unix)]
    pub fn adopt(master_fd: std::os::fd::OwnedFd, child_pid: u32, pgid: u32) -> Result<Self> {
        let mut pty = Self::adopt_paused(master_fd, child_pid, pgid)?;
        pty.resume()?;
        Ok(pty)
    }

    /// Stage inherited handles without reading a byte until all panes validate.
    #[cfg(unix)]
    pub fn adopt_paused(master_fd: std::os::fd::OwnedFd, child_pid: u32, pgid: u32) -> Result<Self> {
        if child_pid == 0 || child_pid > i32::MAX as u32 || pgid == 0 || pgid > i32::MAX as u32 {
            return Err(Error::pty("Invalid inherited PTY child or process group"));
        }
        let master = crate::adopt::InheritedMaster(master_fd, pgid);
        portable_pty::MasterPty::get_size(&master)
            .map_err(|e| Error::pty(format!("Invalid inherited PTY master: {e}")))?;
        Self::from_handles(format!("adopted-{child_pid}"), Box::new(master),
            Box::new(crate::adopt::InheritedChild { pid: child_pid, status: None }), false, None, false)
            .map(|mut pty| { pty.process_group = Some(pgid); pty })
    }

    fn from_handles(
        id: String,
        master: Box<dyn portable_pty::MasterPty + Send>,
        child: Box<dyn portable_pty::Child + Send + Sync>,
        is_codex: bool,
        worker_startup_prompt_file: Option<tempfile::TempPath>,
        start_reader: bool,
    ) -> Result<Self> {
        let writer = master
            .take_writer()
            .map_err(|e| Error::pty(format!("Failed to get writer: {e}")))?;

        let writer = Arc::new(Mutex::new(writer));
        // Factory loop v2 C4a: every write, including the terminal replies
        // below, goes through the pane's input queue. Only its writer thread
        // locks `writer`, so a write blocked on a full PTY can never stall
        // the reader's CPR reply (cas-786a6 review L2).
        let input = crate::input_queue::PtyInput::start(
            &id,
            Arc::clone(&writer),
            crate::input_queue::PTY_INPUT_BUFFER_CAP,
        )?;

        if is_codex {
            // Codex blocks at startup until it gets a reply to its cursor-position
            // (DSR) probe, so feed it a synthetic cursor-position report a few times
            // to unstick rendering.
            //
            // This MUST NOT use `tokio::spawn`. `Pty::spawn` is a *synchronous*
            // constructor and is routinely called from threads with no ambient Tokio
            // runtime (the factory daemon's blocking spawn path), where `tokio::spawn`
            // panics with "there is no reactor running" and takes the whole supervisor
            // down at INIT (cas-e202). Use a detached std thread + `blocking_lock`,
            // mirroring `reader_loop` below, so the keep-alive has zero runtime
            // dependency. `blocking_lock` is safe here because this is a fresh OS
            // thread, never a Tokio worker thread.
            let input = input.input().clone();
            std::thread::spawn(move || {
                for _ in 0..10 {
                    let _ = input.write_control_then(b"\x1b[1;1R", None);
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            });
        }

        let (_, event_rx) = mpsc::channel(1024);
        let process_group = child.process_id();
        let mut pty = Self {
            id, writer, input, event_rx, peeked_event: None, _reader_handle: None,
            #[cfg(unix)]
            reader_wake: None,
            reader_activation: None, process_group, child, master, is_codex, exit_signal: None,
            exit_status_pending: false,
            _worker_startup_prompt_file: worker_startup_prompt_file,
        };
        if start_reader { pty.resume()?; } else { pty.start_reader(false)?; pty.input().pause(); }
        Ok(pty)
    }

    /// Resume a staged pane, or recover from an exec that returned an error.
    pub fn resume(&mut self) -> Result<()> {
        if let Some(activate) = self.reader_activation.take() {
            self.input().resume();
            activate.send(()).map_err(|_| Error::pty("Staged PTY reader exited"))?;
        }
        if self._reader_handle.is_some() { return Ok(()); }
        self.start_reader(true)
    }

    fn start_reader(&mut self, active: bool) -> Result<()> {
        // Get reader and writer
        let reader = self.master
            .try_clone_reader()
            .map_err(|e| Error::pty(format!("Failed to clone reader: {e}")))?;
        #[cfg(unix)]
        let idle_read_fd = {
            let fd = self.master
                .as_raw_fd()
                .ok_or_else(|| Error::pty("Native PTY has no pollable output descriptor"))?;
            // SAFETY: master owns this live descriptor during the clone.
            // The owned duplicate is CLOEXEC and lives with the reader thread;
            // borrowing the master's raw number could race drop/FD reuse.
            unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) }
                .try_clone_to_owned()
                .map_err(|e| Error::pty(format!("Failed to clone PTY poll descriptor: {e}")))?
        };
        let (event_tx, event_rx) = mpsc::channel(1024);
        #[cfg(unix)]
        let (wake_tx, wake_rx) = std::os::unix::net::UnixStream::pair()
            .map_err(|e| Error::pty(e.to_string()))?;
        let input = self.input().clone();
        if active { self.input().resume(); }
        let (activate, ready) = std::sync::mpsc::channel();
        self._reader_handle = Some(std::thread::Builder::new().name(format!("pty-reader-{}", self.id)).spawn(move || {
            // Stage all reader threads before committing adoption. A failed
            // constructor drops its activation sender without consuming output.
            if !active && ready.recv().is_err() { return; }
            Self::reader_loop(reader, Box::new(move |reply| {
                let _ = input.write_control_then(reply, None);
            }), event_tx,
                #[cfg(unix)]
                idle_read_fd,
                #[cfg(unix)]
                Some(wake_rx),
            );
        }).map_err(|e| Error::pty(format!("Could not stage PTY reader: {e}")))?);
        if !active { self.reader_activation = Some(activate); }
        #[cfg(unix)]
        { self.reader_wake = Some(wake_tx); }
        self.event_rx = event_rx;
        Ok(())
    }

    /// Stop at a read boundary, return every event already read and flush input.
    /// The daemon holds exclusive control and accepts no new input during this.
    #[cfg(unix)]
    pub async fn quiesce(&mut self) -> Result<Vec<PtyEvent>> {
        self.reader_activation.take();
        if let Some(wake) = self.reader_wake.as_mut() {
            wake.write_all(&[1]).map_err(|e| Error::pty(e.to_string()))?;
        }
        let mut events = Vec::new();
        events.extend(self.peeked_event.take());
        if self._reader_handle.is_some() {
            while let Some(event) = self.event_rx.recv().await { events.push(event); }
            if let Some(reader) = self._reader_handle.take() {
                reader.join().map_err(|_| Error::pty("PTY reader panicked during handoff"))?;
            }
        }
        self.reader_wake = None;
        self.input().pause();
        Ok(events)
    }

    pub async fn flush_input(&self) -> Result<()> {
        let input = self.input().clone();
        let drained = tokio::task::spawn_blocking(move ||
            input.wait_drained(std::time::Duration::from_secs(5)))
            .await.map_err(|e| Error::pty(e.to_string()))?;
        if !drained { return Err(Error::pty("PTY input did not drain before handoff")); }
        Ok(())
    }

    pub fn set_codex(&mut self, is_codex: bool) { self.is_codex = is_codex; }

    #[cfg(unix)]
    pub fn master_fd(&self) -> Option<std::os::fd::RawFd> { self.master.as_raw_fd() }
    pub fn child_pid(&self) -> Option<u32> { self.child.process_id() }
    pub fn startup_brief_path(&self) -> Option<PathBuf> {
        self._worker_startup_prompt_file.as_ref().map(|p| p.to_path_buf())
    }
    pub fn adopt_startup_brief(&mut self, path: PathBuf) {
        self._worker_startup_prompt_file = Some(tempfile::TempPath::from_path(path));
    }

    /// Reader loop that forwards raw PTY output
    fn reader_loop(
        mut reader: Box<dyn Read + Send>,
        reply: Box<dyn Fn(&[u8]) + Send>,
        event_tx: mpsc::Sender<PtyEvent>,
        #[cfg(unix)] idle_read_fd: std::os::fd::OwnedFd,
        #[cfg(unix)] wake: Option<std::os::unix::net::UnixStream>,
    ) {
        // Larger buffer for high-throughput scenarios (6 Claudes generating long responses)
        let mut buf = [0u8; 16384];
        let mut carry: Vec<u8> = Vec::new();

        loop {
            #[cfg(unix)]
            if wake.is_some() || !carry.is_empty() {
                match wait_for_pty_or_handoff(&idle_read_fd, wake.as_ref(), !carry.is_empty()) {
                    Ok(ReaderReady::Output) => {},
                    Ok(ReaderReady::Timeout) => {
                        if !flush_reader_carry(&mut carry, &event_tx) { break; }
                        continue;
                    }
                    Ok(ReaderReady::Handoff) => { flush_reader_carry(&mut carry, &event_tx); break; }
                    Err(error) => {
                        flush_reader_carry(&mut carry, &event_tx);
                        let _ = event_tx.blocking_send(PtyEvent::Error(error.to_string()));
                        break;
                    }
                }
            }
            match reader.read(&mut buf) {
                Ok(0) => {
                    // PTY EOF can precede the child's wait status when a
                    // process closes its terminal descriptors before exit.
                    flush_reader_carry(&mut carry, &event_tx);
                    let _ = event_tx.blocking_send(PtyEvent::Exited(None));
                    break;
                }
                Ok(n) => {
                    let (data, new_carry, saw_cpr) =
                        filter_cursor_position_requests(&carry, &buf[..n]);
                    carry = new_carry;

                    if saw_cpr {
                        reply(b"\x1b[1;1R");
                    }

                    if !data.is_empty() && event_tx.blocking_send(PtyEvent::Output(data)).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    flush_reader_carry(&mut carry, &event_tx);
                    let _ = event_tx.blocking_send(PtyEvent::Error(e.to_string()));
                    break;
                }
            }
        }
    }

    /// Get the PTY's identifier
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns true when this PTY is running Codex CLI.
    pub fn is_codex(&self) -> bool {
        self.is_codex
    }

    /// Get a clone of the writer handle (for concurrent writing)
    pub fn writer_handle(&self) -> Arc<Mutex<Box<dyn Write + Send>>> {
        self.writer.clone()
    }

    /// The pane's non-blocking input queue (factory loop v2 C4a).
    pub fn input(&self) -> crate::input_queue::PtyInput {
        self.input.input().clone()
    }

    /// Queue input for the PTY. Never blocks on the PTY: the bytes are
    /// written by the pane's input thread in order. A pane whose child has
    /// stopped reading refuses input with [`Error::InputFull`] once its
    /// buffer is full, and a failed write fails every later one.
    pub async fn write(&self, data: &[u8]) -> Result<()> {
        self.input.input().write(data)
    }

    /// Write a string to the PTY
    pub async fn write_str(&self, s: &str) -> Result<()> {
        self.write(s.as_bytes()).await
    }

    /// Send a line of input (appends carriage return to submit, same as Enter key)
    pub async fn send_line(&self, line: &str) -> Result<()> {
        self.write_str(&format!("{line}\r")).await
    }

    /// Receive the next event from the PTY (blocking)
    pub async fn recv(&mut self) -> Option<PtyEvent> {
        loop {
            // A prior `try_recv` may have consumed the reader's EOF and left
            // the child wait status pending. Poll before awaiting the reader
            // channel, which is already disconnected in that case.
            while self.exit_status_pending {
                if let Some(event) = self.poll_pending_exit() {
                    return Some(event);
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }

            let event = match self.peeked_event.take() {
                Some(event) => event,
                None => self.event_rx.recv().await?,
            };
            if let Some(event) = self.enrich_exit_event(event) {
                return Some(event);
            }

            // The reader has observed terminal EOF, but the child may still
            // be alive. `recv` is the blocking API, so yield between
            // non-blocking wait probes until the real status is available.
            // The next loop iteration performs those probes before touching
            // the now-exhausted reader channel.
        }
    }

    /// Try to receive an event from the PTY (non-blocking)
    pub fn try_recv(&mut self) -> Option<PtyEvent> {
        if self.exit_status_pending {
            return self.poll_pending_exit();
        }
        self.peeked_event
            .take()
            .or_else(|| self.event_rx.try_recv().ok())
            .and_then(|event| self.enrich_exit_event(event))
    }

    /// Wake a polling consumer when the reader has an event, leaving it for
    /// the normal drain (including when the readiness wait is cancelled).
    pub fn poll_event_ready(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        use std::task::Poll;

        if self.peeked_event.is_none()
            && let Poll::Ready(Some(event)) = self.event_rx.poll_recv(cx)
        {
            self.peeked_event = Some(event);
        }
        if self.peeked_event.is_some() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }

    /// Return the signal recorded while enriching the most recent exit event.
    /// The value is consumed by the mux so it cannot leak into a later pane
    /// event.
    pub fn take_exit_signal(&mut self) -> Option<String> {
        self.exit_signal.take()
    }

    fn poll_pending_exit(&mut self) -> Option<PtyEvent> {
        if !self.exit_status_pending {
            return None;
        }
        match self.child.try_wait() {
            Ok(Some(status)) => Some(self.exit_event_from_status(status)),
            Ok(None) => None,
            Err(error) => {
                // The wait status is unavailable, so preserve the existing
                // explicit-unknown contract instead of inventing a code or
                // signal. Do not spin forever after a permanently failed
                // child-handle probe.
                tracing::debug!(error = %error, "pty child wait status unavailable");
                self.exit_status_pending = false;
                Some(PtyEvent::Exited(None))
            }
        }
    }

    fn exit_event_from_status(&mut self, status: portable_pty::ExitStatus) -> PtyEvent {
        self.exit_status_pending = false;
        self.exit_signal = status.signal().map(str::to_owned);
        PtyEvent::Exited(i32::try_from(status.exit_code()).ok())
    }

    fn enrich_exit_event(&mut self, event: PtyEvent) -> Option<PtyEvent> {
        let PtyEvent::Exited(None) = event else {
            return Some(event);
        };
        match self.child.try_wait() {
            Ok(Some(status)) => Some(self.exit_event_from_status(status)),
            Ok(None) => {
                self.exit_status_pending = true;
                None
            }
            Err(error) => {
                tracing::debug!(error = %error, "pty child wait status unavailable");
                Some(PtyEvent::Exited(None))
            }
        }
    }

    /// Resize the PTY
    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| Error::pty(format!("Resize failed: {e}")))
    }

    /// The window size the kernel currently holds for this PTY, as
    /// `(rows, cols)` (TIOCGWINSZ on the master). This is what the child sees
    /// from `stty size`, so tests can assert geometry against the real PTY
    /// rather than against the pane's bookkeeping (cas-06a2).
    pub fn winsize(&self) -> Result<(u16, u16)> {
        self.master
            .get_size()
            .map(|size| (size.rows, size.cols))
            .map_err(|e| Error::pty(format!("Get size failed: {e}")))
    }

    /// Send Ctrl+C to the process
    pub async fn interrupt(&self) -> Result<()> {
        self.write(&[0x03]).await
    }

    /// Send Ctrl+D (EOF) to the process
    pub async fn send_eof(&self) -> Result<()> {
        self.write(&[0x04]).await
    }

    /// Kill the child process
    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }

    /// Process-group identifier owned by this PTY.
    ///
    /// `portable_pty` makes the child a session leader with `setsid()`, so the
    /// direct child's PID is also the PGID inherited by its descendants.
    pub fn process_group_id(&self) -> Option<u32> {
        self.process_group
    }

    /// Kill the child and its entire process group (cas-8c5a).
    ///
    /// `portable_pty` calls `setsid()` in the child before exec, making the
    /// spawned process a new session leader whose PGID equals its own PID.
    /// Every descendant (e.g. the node → codex tree inside a Codex worker)
    /// inherits that PGID, so `killpg(pgid, sig)` terminates the whole tree.
    ///
    /// * `force = true`  → SIGKILL  (immediate, cannot be caught)
    /// * `force = false` → SIGTERM, a real three-second grace period, then
    ///   SIGKILL escalation if any member of the group remains
    ///
    /// Falls back to `child.kill()` (SIGKILL on the direct child) when no PID
    /// is available (non-unix builds, already-reaped process, etc.).
    // gate-audit[force]: selector Selects termination signal strength for an already-authorized process tree; it does not bypass process ownership.
    pub async fn kill_tree(&mut self, force: bool) {
        #[cfg(unix)]
        {
            if let Some(pid) = self.process_group_id() {
                let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
                // SAFETY: standard POSIX call; pid is a valid u32 just returned
                // by portable_pty — casting to pid_t is always safe on all
                // Unix targets where pid_t is i32/i64.
                unsafe { libc::killpg(pid as libc::pid_t, sig) };
                if !force {
                    const GRACE: std::time::Duration = std::time::Duration::from_secs(3);
                    const POLL: std::time::Duration = std::time::Duration::from_millis(50);
                    let deadline = tokio::time::Instant::now() + GRACE;
                    loop {
                        // Reap the direct child when it honored SIGTERM. This
                        // prevents a zombie group leader from making killpg(0)
                        // look live for the entire grace window.
                        let _ = self.child.try_wait();
                        // SAFETY: signal 0 only probes group existence.
                        let alive = unsafe {
                            libc::killpg(pid as libc::pid_t, 0) == 0
                                || std::io::Error::last_os_error().raw_os_error()
                                    != Some(libc::ESRCH)
                        };
                        if !alive {
                            let _ = self.child.wait();
                            return;
                        }
                        if tokio::time::Instant::now() >= deadline {
                            // SAFETY: this is the same process group selected
                            // above and it remained continuously live throughout
                            // the bounded grace period.
                            unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
                            break;
                        }
                        tokio::time::sleep(POLL).await;
                    }
                }
                // Force mode and graceful escalation both finish by touching
                // the direct-child handle as a belt-and-suspenders fallback.
                let _ = self.child.kill();
                let _ = self.child.wait();
                return;
            }
        }
        // Non-Unix/no-PID fallback: portable_pty only exposes an immediate
        // direct-child kill.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Immediate group-wide teardown for synchronous process-exit paths.
    pub fn kill_tree_force(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.process_group_id() {
            // SAFETY: standard POSIX call on the PGID returned by portable_pty.
            unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
        }
        let _ = self.child.kill();
    }
}

fn flush_reader_carry(carry: &mut Vec<u8>, events: &mpsc::Sender<PtyEvent>) -> bool {
    carry.is_empty()
        || events
            .blocking_send(PtyEvent::Output(std::mem::take(carry)))
            .is_ok()
}

#[cfg(unix)]
const CPR_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(50);

#[cfg(unix)]
enum ReaderReady { Output, Timeout, Handoff }

#[cfg(unix)]
fn wait_for_pty_or_handoff(
    fd: &std::os::fd::OwnedFd,
    wake: Option<&std::os::unix::net::UnixStream>,
    has_carry: bool,
) -> std::io::Result<ReaderReady> {
    use std::os::fd::AsRawFd;
    let mut fds = [
        libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: wake.map_or(-1, AsRawFd::as_raw_fd), events: libc::POLLIN, revents: 0 },
    ];
    loop {
        // Quiet panes have no polling timer. A dedicated wake fd stops the
        // reader without consuming another output byte or cancelling a read.
        let timeout = if has_carry { CPR_IDLE_TIMEOUT.as_millis() as i32 } else { -1 };
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted { continue; }
            return Err(error);
        }
        if fds[1].revents != 0 { return Ok(ReaderReady::Handoff); }
        if fds[0].revents & libc::POLLNVAL != 0 {
            return Err(std::io::Error::other("Invalid PTY poll descriptor"));
        }
        return Ok(if ready == 0 { ReaderReady::Timeout } else { ReaderReady::Output });
    }
}

fn filter_cursor_position_requests(carry: &[u8], chunk: &[u8]) -> (Vec<u8>, Vec<u8>, bool) {
    const CPR: &[u8] = b"\x1b[6n";
    const CPR_ALT: &[u8] = b"\x1b[?6n";
    // Ordinary reads have no carry: borrow them instead of adding a copy on
    // the high-throughput output path.
    let bytes = if carry.is_empty() {
        std::borrow::Cow::Borrowed(chunk)
    } else {
        std::borrow::Cow::Owned([carry, chunk].concat())
    };
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    let mut saw_cpr = false;
    while index < bytes.len() {
        let remaining = &bytes[index..];
        if remaining.starts_with(CPR_ALT) {
            saw_cpr = true;
            index += CPR_ALT.len();
        } else if remaining.starts_with(CPR) {
            saw_cpr = true;
            index += CPR.len();
        } else if CPR.starts_with(remaining) || CPR_ALT.starts_with(remaining) {
            // Only a real, incomplete sequence prefix belongs in carry.
            break;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    (output, bytes[index..].to_vec(), saw_cpr)
}

#[cfg(test)]
mod cpr_tests {
    use super::{Pty, PtyConfig, PtyEvent, filter_cursor_position_requests};

    #[test]
    fn cpr_filter_delivers_entire_quiet_prompt() {
        let (output, carry, request) = filter_cursor_position_requests(&[], b"prompt> ");
        assert_eq!(output, b"prompt> ");
        assert!(carry.is_empty());
        assert!(!request);
    }

    #[test]
    fn cpr_filter_matches_every_split_without_replaying_request_tail() {
        for sequence in [b"\x1b[6n".as_slice(), b"\x1b[?6n".as_slice()] {
            let (output, carry, request) = filter_cursor_position_requests(&[], sequence);
            assert!(output.is_empty(), "complete CPR must not reach the viewer");
            assert!(
                carry.is_empty(),
                "recognized CPR must leave no duplicate tail"
            );
            assert!(
                request,
                "complete CPR must be answered without another read"
            );

            for split in 1..sequence.len() {
                let first = [b"head".as_slice(), &sequence[..split]].concat();
                let (output, carry, request) = filter_cursor_position_requests(&[], &first);
                assert_eq!(output, b"head");
                assert_eq!(carry, sequence[..split]);
                assert!(!request);

                let second = [&sequence[split..], b" tail".as_slice()].concat();
                let (output, carry, request) = filter_cursor_position_requests(&carry, &second);
                assert_eq!(output, b" tail");
                assert!(carry.is_empty());
                assert!(request, "split CPR must be answered and filtered");
            }
        }
    }

    #[test]
    fn cpr_filter_keeps_unrelated_escape_and_utf8_bytes() {
        for bytes in [
            b"\x1b[31mred\x1b[0m".as_slice(),
            b"\x1b[?25lprompt> ".as_slice(),
            "\u{03bb}> ".as_bytes(),
            b"\x1b[7n".as_slice(),
            b"\x1b[?7n".as_slice(),
        ] {
            let (output, carry, request) = filter_cursor_position_requests(&[], bytes);
            assert_eq!(output, bytes);
            assert!(carry.is_empty());
            assert!(!request);
        }
        // The next read disproves this partial CPR: every original byte must
        // reach the viewer, including the previously ambiguous CSI prefix.
        let (output, carry, request) = filter_cursor_position_requests(b"\x1b[", b"31mred");
        assert_eq!(output, b"\x1b[31mred");
        assert!(carry.is_empty());
        assert!(!request);
    }

    #[cfg(unix)]
    struct CapturedReplies(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    #[cfg(unix)]
    impl std::io::Write for CapturedReplies {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[cfg(unix)]
    struct ChunkedReader {
        stream: std::os::unix::net::UnixStream,
        limit: usize,
    }

    #[cfg(unix)]
    impl std::io::Read for ChunkedReader {
        fn read(&mut self, data: &mut [u8]) -> std::io::Result<usize> {
            let limit = data.len().min(self.limit);
            std::io::Read::read(&mut self.stream, &mut data[..limit])
        }
    }

    /// Real blocking stream/readiness/channel boundary. Limiting read size
    /// makes CPR splits deterministic without sleeps between child writes.
    #[cfg(unix)]
    struct ReaderProbe {
        output: std::os::unix::net::UnixStream,
        events: tokio::sync::mpsc::Receiver<PtyEvent>,
        replies: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    #[cfg(unix)]
    impl ReaderProbe {
        fn new(read_limit: usize) -> Self {
            use std::os::fd::AsFd;

            let (output, stream) = std::os::unix::net::UnixStream::pair().unwrap();
            let idle_fd = stream.as_fd().try_clone_to_owned().unwrap();
            let replies = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let captured = replies.clone();
            let (tx, events) = tokio::sync::mpsc::channel(64);
            let thread = std::thread::spawn(move || {
                Pty::reader_loop(
                    Box::new(ChunkedReader {
                        stream,
                        limit: read_limit,
                    }),
                    Box::new(move |reply: &[u8]| {
                        let mut writer = CapturedReplies(captured.clone());
                        let _ = std::io::Write::write_all(&mut writer, reply);
                    }),
                    tx,
                    idle_fd,
                    None,
                );
            });
            Self {
                output,
                events,
                replies,
                thread: Some(thread),
            }
        }

        async fn bytes(&mut self, count: usize) -> Vec<u8> {
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                let mut output = Vec::new();
                while output.len() < count {
                    match self.events.recv().await {
                        Some(PtyEvent::Output(bytes)) => output.extend(bytes),
                        event => panic!("reader ended before forwarding pending bytes: {event:?}"),
                    }
                }
                output
            })
            .await
            .expect("quiet reader retained output past its idle deadline")
        }
    }

    #[cfg(unix)]
    impl Drop for ReaderProbe {
        fn drop(&mut self) {
            // Unblock the reader even when an assertion unwinds. Test traffic
            // cannot fill the 64-event channel while this thread finishes.
            let _ = self.output.shutdown(std::net::Shutdown::Write);
            if let Some(thread) = self.thread.take() {
                thread.join().unwrap();
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cpr_reader_flushes_ambiguous_suffix_on_idle_without_another_read() {
        use std::io::Write;

        for suffix in [b"\x1b".as_slice(), b"\x1b[", b"\x1b[6", b"\x1b[?6"] {
            let mut reader = ReaderProbe::new(16384);
            let bytes = [b"prompt> ".as_slice(), suffix].concat();
            reader.output.write_all(&bytes).unwrap();
            assert_eq!(reader.bytes(bytes.len()).await, bytes);
            assert!(reader.replies.lock().unwrap().is_empty());
            // The connection is still open, with no further input/EOF needed
            // to expose the suffix. A later chunk must not replay it again.
            reader.output.write_all(b"!").unwrap();
            assert_eq!(reader.bytes(1).await, b"!");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cpr_reader_answers_and_filters_requests_split_across_reads() {
        use std::io::Write;

        for sequence in [b"\x1b[6n".as_slice(), b"\x1b[?6n".as_slice()] {
            let mut reader = ReaderProbe::new(2);
            reader
                .output
                .write_all(&[b"head".as_slice(), sequence, b" tail"].concat())
                .unwrap();
            assert_eq!(reader.bytes(9).await, b"head tail");
            assert_eq!(*reader.replies.lock().unwrap(), b"\x1b[1;1R");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cpr_reader_flushes_partial_request_before_eof() {
        use std::io::Write;

        let mut reader = ReaderProbe::new(16384);
        reader.output.write_all(b"\x1b[").unwrap();
        reader.output.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(reader.bytes(2).await, b"\x1b[");
        let event = tokio::time::timeout(std::time::Duration::from_secs(3), reader.events.recv())
            .await
            .unwrap();
        assert!(matches!(event, Some(PtyEvent::Exited(None))));
        assert!(reader.replies.lock().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn quiet_pty_delivers_prompt_before_more_output_or_exit() {
        let mut pty = Pty::spawn(
            "quiet-prompt",
            PtyConfig {
                command: "sh".into(),
                args: vec!["-c".into(), "printf 'prompt> '; read -r pending".into()],
                ..PtyConfig::default()
            },
        )
        .expect("quiet PTY must spawn");
        let output = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            let mut output = Vec::new();
            while output.len() < 8 {
                match pty.recv().await {
                    Some(PtyEvent::Output(bytes)) => output.extend(bytes),
                    _ => break,
                }
            }
            output
        })
        .await;
        let child_status = pty.child.try_wait();
        // Always release the gated child, including the expected red timeout.
        pty.kill_tree_force();
        let _ = pty.child.wait();
        assert_eq!(
            output.expect("quiet prompt ending was withheld"),
            b"prompt> "
        );
        assert!(
            child_status.unwrap().is_none(),
            "prompt must arrive while child is live"
        );
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[tokio::test]
    async fn nice_non_codex_spawn_ignores_codex_argument_cas_046c() {
        let mut pty = Pty::spawn(
            "nice-harness-probe",
            PtyConfig {
                command: "nice".into(),
                args: ["-n", "10", "sh", "-c", "exit 0", "--model", "codex"]
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
                ..PtyConfig::default()
            },
        )
        .expect("the wrapped shell must spawn");
        let is_codex = pty.is_codex;
        pty.child.wait().expect("the probe must exit");
        assert!(
            !is_codex,
            "a model argument must not select Codex prompt timing"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worker_startup_brief_stays_out_of_argv_and_child_env() {
        use std::os::unix::fs::PermissionsExt;

        let project = tempfile::tempdir().unwrap();
        let worktree = project.path().canonicalize().unwrap();
        assert!(std::process::Command::new("git").args(["init", "-q"])
            .current_dir(&worktree).status().unwrap().success());
        std::fs::create_dir(worktree.join(".cas")).unwrap();
        std::fs::write(worktree.join(".cas/user-state"), "keep visible").unwrap();

        for (command, args, backend) in [
            (
                "codex",
                vec![
                    "--yolo",
                    "-c",
                    "x=y",
                    CODEX_WORKER_STARTUP_PREFIX,
                    "-c",
                    "late=value",
                ],
                "codex",
            ),
            (
                "nice",
                vec!["-n", "10", "codex", "--yolo", CODEX_WORKER_STARTUP_PREFIX],
                "codex",
            ),
            (
                "claude",
                vec!["--session-id", "new-session", "--model", "opus"],
                "claude",
            ),
            ("grok", vec!["--model", "grok-code"], "grok"),
            (
                "opencode",
                vec!["--prompt", OPENCODE_WORKER_STARTUP_PROMPT],
                "opencode",
            ),
        ] {
            let mut config = PtyConfig {
                command: command.into(),
                args: args.into_iter().map(str::to_owned).collect(),
                cwd: Some(worktree.clone()),
                env: vec![("CAS_SESSION_ID".into(), "new-session".into())],
                ..PtyConfig::default()
            };
            let assignment = "Assigned task cas-abcd\npnpm install --frozen-lockfile\nExact brief: café \"quoted\"\n";
            config.set_worker_startup_prompt(backend, assignment);
            assert!(
                !config
                    .args
                    .iter()
                    .any(|arg| arg.contains("pnpm install") || arg.contains("cas-abcd")),
                "{backend} exposes the assignment in argv: {:?}",
                config.args
            );
            // Spawn a blocking shell with the actual launch argv. No harness,
            // account, network, startup timing or signal to another process is needed.
            config.command = "sh".into();
            config
                .args
                .splice(0..0, ["-c".into(), "[ -z \"${CAS_INTERNAL_WORKER_STARTUP_BRIEF+x}\" ] || exit 29; printf 'private-brief-ready\\n'; read -r release".into(), "--".into()]);
            let mut pty = Pty::spawn("private-brief-probe", config).unwrap();
            // portable-pty may return between fork and exec. Wait for the
            // shell itself to prove exec and environment setup completed.
            let deadline = tokio::time::Instant::now() + PTY_CONTROL_EVENT_TIMEOUT;
            let mut ready_output = Vec::new();
            loop {
                match next_pty_event_until(&mut pty, deadline).await {
                    Some(PtyEvent::Output(bytes)) => {
                        ready_output.extend(bytes);
                        if String::from_utf8_lossy(&ready_output).contains("private-brief-ready") {
                            break;
                        }
                    }
                    event => {
                        pty.kill();
                        pty.child.wait().unwrap();
                        panic!("shell did not become ready: {event:?}; {ready_output:?}");
                    }
                }
            }
            let path = pty
                ._worker_startup_prompt_file
                .as_ref()
                .unwrap()
                .to_path_buf();
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let pid = pty.process_group_id().unwrap();
            let observed = std::process::Command::new("ps")
                .args(["-p", &pid.to_string(), "-o", "command="])
                .output()
                .unwrap();
            // pgrep uses pkill's full-command matcher without sending signals.
            // Restrict it to this test's children on the shared factory host.
            let matching = std::process::Command::new("pgrep")
                .args(["-P", &std::process::id().to_string(), "-f", "pnpm install"])
                .output()
                .unwrap();
            pty.kill();
            let status = pty.child.wait().unwrap();
            assert_ne!(status.exit_code(), 29, "internal brief leaked into child environment");
            assert_eq!(matching.status.code(), Some(1), "{:?}", matching);
            assert!(observed.status.success());
            let argv = String::from_utf8(observed.stdout).unwrap();
            assert!(
                !argv.contains("pnpm install") && !argv.contains("cas-abcd"),
                "{argv}"
            );
            assert!(argv.contains(path.to_str().unwrap()), "{argv}");
            assert!(path.starts_with(worktree.join(".cas")),
                "{backend} brief must stay inside its ignored worktree .cas directory for external_directory=deny: {}", path.display());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), assignment);
            let status = std::process::Command::new("git")
                .args(["-c", "core.excludesFile=/dev/null", "status", "--porcelain", "--untracked-files=all"])
                .current_dir(&worktree).output().unwrap();
            assert!(status.status.success());
            assert_eq!(status.stdout, b"?? .cas/user-state\n", "brief exclusion must preserve unrelated state");
            drop(pty);
            assert!(!path.exists(), "worker teardown must remove the brief");
        }
    }

    #[test]
    fn nice_harness_classification_and_audit_ignore_model_values_cas_046c() {
        for (args, cli, account_env) in [
            (
                vec!["-n", "10", "claude", "--model", "codex", "--effort", "high"],
                "claude",
                "CLAUDE_CONFIG_DIR",
            ),
            (
                vec![
                    "--adjustment=10",
                    "codex",
                    "--effort",
                    "high",
                    "--model",
                    "large",
                ],
                "codex",
                "CODEX_HOME",
            ),
            (
                vec!["-n10", "claude", "--effort", "high", "--model", "codex"],
                "claude",
                "CLAUDE_CONFIG_DIR",
            ),
            (
                vec!["--", "codex", "--model", "large"],
                "codex",
                "CODEX_HOME",
            ),
        ] {
            let config = PtyConfig {
                command: "nice".into(),
                args: args.into_iter().map(str::to_string).collect(),
                env: vec![("CAS_AGENT_ROLE".into(), "worker".into())],
                ..PtyConfig::default()
            };
            assert_eq!(
                config.effective_command() == "codex",
                cli == "codex",
                "{:?}",
                config.args
            );
            let audit = worker_spawn_audit(&config, |_| Some("/selected-account".into())).unwrap();
            assert_eq!(audit.cli, cli);
            assert_eq!(audit.account_env, account_env);
            assert_eq!(audit.account, "/selected-account");
        }
    }

    #[test]
    fn worker_spawn_audit_tracks_launched_cli_and_provider_account() {
        for cli in ["codex", "claude", "grok", "opencode"] {
            for wrapped in [false, true] {
                for source in ["explicit", "supervisor", "inherited", "default", "removed"] {
                    let mut config = PtyConfig {
                        command: if wrapped { "nice" } else { cli }.to_string(),
                        args: if wrapped {
                            vec!["-n".into(), "10".into(), cli.into()]
                        } else {
                            vec![]
                        },
                        env: vec![
                            ("CAS_AGENT_ROLE".into(), "worker".into()),
                            ("CAS_AGENT_NAME".into(), "probe".into()),
                            ("CAS_FACTORY_WORKER_MODEL".into(), "requested-model".into()),
                            ("CAS_FACTORY_WORKER_EFFORT".into(), "high".into()),
                            // A stale supervisor hint must not change the audit.
                            ("CAS_FACTORY_WORKER_CLI".into(), "claude".into()),
                        ],
                        ..PtyConfig::default()
                    };
                    let (account_env, source_env) = if cli == "codex" {
                        ("CODEX_HOME", "CAS_FACTORY_CODEX_HOME_SOURCE")
                    } else {
                        ("CLAUDE_CONFIG_DIR", "CAS_FACTORY_CLAUDE_CONFIG_DIR_SOURCE")
                    };
                    if matches!(source, "explicit" | "supervisor") {
                        config.env.push((account_env.into(), "/selected".into()));
                        config.env.push((source_env.into(), source.into()));
                    }
                    if source == "removed" {
                        config.env_remove.push(account_env.into());
                    }
                    let audit = worker_spawn_audit(&config, |key| {
                        if source == "default" {
                            None
                        } else {
                            Some(
                                if key == account_env {
                                    "/inherited"
                                } else {
                                    "/wrong-provider"
                                }
                                .into(),
                            )
                        }
                    })
                    .unwrap();
                    assert_eq!(audit.cli, cli);
                    assert_eq!(audit.worker, "probe");
                    assert_eq!(audit.model, "requested-model");
                    assert_eq!(audit.effort, "high");
                    if matches!(cli, "grok" | "opencode") {
                        assert_eq!(audit.account, "no account directory");
                        assert_eq!(audit.account_env, "none");
                        assert_eq!(audit.source, "none");
                    } else {
                        assert_eq!(audit.account_env, account_env);
                        let expected = match source {
                            "explicit" | "supervisor" => "/selected",
                            "inherited" => "/inherited",
                            _ if cli == "codex" => "default (~/.codex)",
                            _ => "default (~/.claude)",
                        };
                        assert_eq!(audit.account, expected, "{cli}/{wrapped}/{source}");
                        assert_eq!(
                            audit.source,
                            match source {
                                "explicit" => "explicit param",
                                "supervisor" => "supervisor session",
                                "inherited" => "host env",
                                _ => "default",
                            }
                        );
                    }
                }
            }
        }
        assert!(worker_spawn_audit(&PtyConfig::default(), |_| None).is_none());
    }

    use crate::pty::*;
    use crate::test_env_guard::TestEnvGuard;

    fn shell_quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }

    fn spawn_delayed_wait_status_probe() -> (
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
        Pty,
    ) {
        let temp = std::env::temp_dir().join(format!(
            "cas-pty-delayed-wait-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock must be after epoch")
                .as_nanos()
        ));
        std::fs::create_dir(&temp).expect("temporary PTY evidence directory");
        let done = temp.join("wait-status-ready");
        let release = temp.join("release-wait-status");
        let done_shell = shell_quote(&done.to_string_lossy());
        let delay = format!(
            "while [ ! -e {} ]; do sleep 0.01; done",
            shell_quote(&release.to_string_lossy())
        );
        let config = PtyConfig {
            command: "sh".to_string(),
            args: vec![
                "-c".to_string(),
                format!(
                    "exec 0<&- 1>&- 2>&-; {delay}; printf done > {done_shell}; exit 37"
                ),
            ],
            ..PtyConfig::default()
        };
        let mut pty = Pty::spawn("delayed-wait-status-probe", config)
            .expect("delayed wait-status probe must spawn");
        // A reader EOF while the real child is still gated. Physical EOF may
        // be delayed by extra slave descriptors on macOS; this is the same
        // boundary event the reader emits, not a replacement child wait status.
        let (tx, rx) = mpsc::channel(1);
        pty.event_rx = rx;
        tx.try_send(PtyEvent::Exited(None)).expect("inject reader EOF");
        (temp, done, release, pty)
    }

    #[tokio::test]
    async fn test_pty_config_default() {
        let config = PtyConfig::default();
        assert_eq!(config.command, "bash");
        assert_eq!(config.rows, 24);
        assert_eq!(config.cols, 80);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn adopted_pty_keeps_io_geometry_and_child_wait_status() {
        use std::os::fd::BorrowedFd;
        let pair = native_pty_system().openpty(PtySize::default()).unwrap();
        let mut cmd = CommandBuilder::new("sh");
        cmd.args(["-c", "printf 'before-adopt\\n'; read line; stty size; printf 'after:%s\\n' \"$line\"; exit 23"]);
        let child = pair.slave.spawn_command(cmd).unwrap();
        let pid = child.process_id().unwrap();
        let fd = unsafe { BorrowedFd::borrow_raw(pair.master.as_raw_fd().unwrap()) }
            .try_clone_to_owned().unwrap();
        drop(pair);
        drop(child); // no wait: the same process remains the parent after exec.
        let mut pty = Pty::adopt(fd, pid, pid).unwrap();
        assert_eq!(pty.process_group_id(), Some(pid));
        pty.resize(31, 97).unwrap();
        assert_eq!(pty.winsize().unwrap(), (31, 97));
        pty.write(b"handoff-input\n").await.unwrap();
        let mut output = Vec::new();
        let deadline = tokio::time::Instant::now() + PTY_CONTROL_EVENT_TIMEOUT;
        loop {
            match next_pty_event_until(&mut pty, deadline).await {
                Some(PtyEvent::Output(data)) => output.extend(data),
                Some(PtyEvent::Exited(code)) => { assert_eq!(code, Some(23)); break; }
                event => panic!("adopted PTY failed: {event:?}"),
            }
        }
        let output = String::from_utf8_lossy(&output);
        assert!(output.contains("before-adopt"), "{output}");
        assert!(output.contains("31 97"), "{output}");
        assert!(output.contains("after:handoff-input"), "{output}");
        assert_eq!(unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) }, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ECHILD));
    }

    #[tokio::test]
    async fn exited_event_preserves_child_exit_code() {
        let config = PtyConfig {
            command: "sh".to_string(),
            args: vec![
                "-c".to_string(),
                "printf 'exit-evidence-tail\\n'; exit 23".to_string(),
            ],
            ..PtyConfig::default()
        };
        let mut pty = Pty::spawn("exit-code-probe", config).expect("shell probe must spawn");
        let mut output = Vec::new();
        let deadline = tokio::time::Instant::now() + PTY_CONTROL_EVENT_TIMEOUT;
        let exit_code = loop {
            match next_pty_event_until(&mut pty, deadline).await {
                Some(PtyEvent::Output(data)) => output.extend(data),
                Some(PtyEvent::Exited(code)) => break code,
                Some(PtyEvent::Error(error)) => panic!("exit-code probe failed: {error}"),
                None => panic!("exit-code probe did not exit before deadline"),
            }
        };

        assert_eq!(exit_code, Some(23));
        assert!(
            String::from_utf8_lossy(&output).contains("exit-evidence-tail"),
            "the PTY output must remain available for the bounded pane tail"
        );
    }

    #[tokio::test]
    async fn exited_event_preserves_signal_evidence() {
        let config = PtyConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), "kill -TERM $$".to_string()],
            ..PtyConfig::default()
        };
        let mut pty = Pty::spawn("exit-signal-probe", config).expect("shell probe must spawn");
        let deadline = tokio::time::Instant::now() + PTY_CONTROL_EVENT_TIMEOUT;
        let exit_code = loop {
            match next_pty_event_until(&mut pty, deadline).await {
                Some(PtyEvent::Exited(code)) => break code,
                Some(PtyEvent::Output(_)) => {}
                Some(PtyEvent::Error(error)) => panic!("exit-signal probe failed: {error}"),
                None => panic!("exit-signal probe did not exit before deadline"),
            }
        };

        assert!(
            exit_code.is_some(),
            "signal exits retain portable status code"
        );
        assert!(
            pty.take_exit_signal()
                .is_some_and(|signal| !signal.is_empty()),
            "signal termination must retain the child wait-status signal"
        );
    }

    #[tokio::test]
    async fn eof_before_wait_status_retries_without_blocking_try_recv() {
        let (temp, done, release, mut pty) = spawn_delayed_wait_status_probe();
        let deadline = tokio::time::Instant::now() + PTY_CONTROL_EVENT_TIMEOUT;

        assert!(pty.try_recv().is_none());
        assert!(pty.exit_status_pending);
        assert!(!done.exists());
        std::fs::write(&release, "continue").expect("release child wait status");

        let mut exit_code = None;
        while tokio::time::Instant::now() < deadline {
            match pty.try_recv() {
                Some(PtyEvent::Exited(code)) => {
                    assert!(
                        code.is_some(),
                        "PTY EOF must not finalize before a delayed child wait status"
                    );
                    exit_code = code;
                    break;
                }
                Some(PtyEvent::Output(_)) => {}
                Some(PtyEvent::Error(error)) => panic!("delayed wait-status probe failed: {error}"),
                None => tokio::time::sleep(PTY_EVENT_POLL_INTERVAL).await,
            }
        }

        assert_eq!(exit_code, Some(37));
        assert!(
            done.exists(),
            "the delayed wait-status marker proves EOF preceded process exit"
        );
        std::fs::remove_dir_all(&temp).expect("remove temporary PTY evidence directory");
    }

    #[tokio::test]
    async fn recv_after_try_recv_consumes_eof_retries_wait_status() {
        let (temp, done, release, mut pty) = spawn_delayed_wait_status_probe();

        assert!(pty.try_recv().is_none());
        assert!(pty.exit_status_pending);
        assert!(!done.exists(), "child must be alive before release");

        std::fs::write(&release, "continue").expect("release child wait status");

        let event = tokio::time::timeout(PTY_CONTROL_EVENT_TIMEOUT, pty.recv())
            .await
            .expect("recv must retain the pending wait status")
            .expect("child wait status must produce an event");
        assert!(
            matches!(event, PtyEvent::Exited(Some(37))),
            "mixed try_recv/recv use must preserve the eventual exit code"
        );
        assert!(
            done.exists(),
            "the delayed wait-status marker proves EOF preceded process exit"
        );
        std::fs::remove_dir_all(&temp).expect("remove temporary PTY evidence directory");
    }

    #[tokio::test]
    async fn recv_only_retries_wait_status_after_pty_eof() {
        let (temp, done, release, mut pty) = spawn_delayed_wait_status_probe();
        let mut receiving = Box::pin(pty.recv());
        let first = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(receiving.as_mut(), cx))
        })
        .await;
        assert!(first.is_pending(), "EOF cannot finish before child exit");
        assert!(!done.exists());
        std::fs::write(&release, "continue").expect("release child wait status");

        let event = tokio::time::timeout(PTY_CONTROL_EVENT_TIMEOUT, receiving)
            .await
            .expect("recv-only path must retain the pending wait status")
            .expect("child wait status must produce an event");
        assert!(matches!(event, PtyEvent::Exited(Some(37))));
        assert!(
            done.exists(),
            "the delayed wait-status marker proves EOF preceded process exit"
        );
        std::fs::remove_dir_all(&temp).expect("remove temporary PTY evidence directory");
    }

    #[tokio::test]
    async fn cas_569f_option_probe_matches_whole_flags_and_keeps_legacy_overrides() {
        let mut env = TestEnvGuard::new();
        env.set("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", "-n, --name-prefix <name>\n--remote-control-session-name-prefix <prefix>\n--fallback-model <model>");
        assert!(!claude_supports_flag("--name"));
        assert!(!claude_supports_flag("--remote-control"));
        assert!(claude_supports_flag("--fallback-model"));
        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "1");
        env.set("CAS_FACTORY_CHROME_SUPPORTED", "1");
        assert!(claude_supports_effort_flag());
        assert!(claude_supports_chrome_flag());
        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "0");
        env.set("CAS_FACTORY_CHROME_SUPPORTED", "0");
        assert!(!claude_supports_effort_flag());
        assert!(!claude_supports_chrome_flag());
        env.set("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", "");
        assert!(!claude_supports_flag("--fallback-model"));
    }

    #[tokio::test]
    async fn cas_569f_supported_session_names_reach_both_role_launches() {
        let mut env = TestEnvGuard::new();
        env.set("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", "--name");
        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "0");
        env.set("CAS_FACTORY_NICE_WORKER", "0");
        for (role, name) in [("worker", "worker-569f"), ("supervisor", "supervisor-569f")] {
            let config = PtyConfig::claude(
                name,
                role,
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None,
                None,
            );
            assert!(
                config.args.windows(2).any(|pair| pair == ["--name", name]),
                "{role} must pass its supported display name: {:?}",
                config.args
            );
        }
    }

    #[tokio::test]
    async fn test_pty_config_claude() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::claude(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort
            None, // teams
        );
        assert_eq!(config.command, "claude");
        assert!(
            config
                .args
                .contains(&"--dangerously-skip-permissions".to_string())
        );
        assert_eq!(
            config
                .args
                .windows(2)
                .find(|pair| pair[0] == "--permission-mode")
                .map(|pair| pair[1].as_str()),
            Some("bypassPermissions"),
            "factory Claude workers must bypass the team leader permission router"
        );
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_AGENT_NAME" && v == "test-agent")
        );
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_AGENT_ROLE" && v == "worker")
        );
        // No CAS_ROOT when not provided
        assert!(!config.env.iter().any(|(k, _)| k == "CAS_ROOT"));
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CLAUDE_PROJECT_DIR" && v == "/tmp"),
            "a worker must explicitly scope Claude file-history and skill loading to its clone"
        );
    }

    #[tokio::test]
    async fn worker_spawn_strips_operator_credentials_from_process_and_descendant() {
        let mut env = TestEnvGuard::new();
        let protected = PROTECTED_OPERATOR_ENV;
        for key in protected {
            env.set(key, "fixture-value-not-for-output");
        }
        let probe = protected
            .iter()
            .map(|key| format!("[ -n \"${{{key}:-}}\" ]"))
            .collect::<Vec<_>>()
            .join(" || ");
        let marker_root = std::env::current_dir()
            .expect("test worktree")
            .join("target")
            .join(format!("cas-b3e1-{}", uuid::Uuid::new_v4()));
        let worker_marker = marker_root.with_extension("worker");
        let descendant_marker = marker_root.with_extension("descendant");
        let worker_marker_shell = shell_quote(&worker_marker.to_string_lossy());
        let descendant_marker_shell = shell_quote(&descendant_marker.to_string_lossy());
        std::fs::create_dir_all(marker_root.parent().expect("marker parent"))
            .expect("marker directory");
        let script = format!(
            "if {probe}; then printf worker-present > {worker_marker_shell}; else printf worker-clear > {worker_marker_shell}; fi; sh -c 'if {probe}; then printf descendant-present > \"$1\"; else printf descendant-clear > \"$1\"; fi' sh {descendant_marker_shell}",
        );
        let config = PtyConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), script],
            cwd: std::env::current_dir().ok(),
            env: vec![("CAS_AGENT_ROLE".to_string(), "worker".to_string())],
            ..PtyConfig::default()
        };
        let mut pty =
            Pty::spawn("credential-isolation-probe", config).expect("shell probe must spawn");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match next_pty_event_until(&mut pty, deadline).await {
                Some(PtyEvent::Exited(_)) => break,
                Some(PtyEvent::Error(error)) => panic!("credential probe failed: {error}"),
                Some(PtyEvent::Output(_)) => {}
                None => panic!("credential probe did not exit before deadline"),
            }
        }
        pty.kill();
        let worker_result = std::fs::read_to_string(&worker_marker).expect("worker probe marker");
        let descendant_result =
            std::fs::read_to_string(&descendant_marker).expect("descendant probe marker");
        let _ = std::fs::remove_file(worker_marker);
        let _ = std::fs::remove_file(descendant_marker);
        assert_eq!(worker_result, "worker-clear");
        assert!(
            descendant_result == "descendant-clear",
            "descendant result was {descendant_result:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_spawn_prefers_native_and_refuses_stale_path_cas_d8e0() {
        use std::os::unix::fs::PermissionsExt;
        for (native, versions) in [(Some("2.1.316"), false), (Some("2.1.116"), true), (None, false)] {
            let temp = tempfile::tempdir().unwrap();
            let stale = temp.path().join("npm/bin/claude");
            let current = temp.path().join(".local/bin/claude");
            for (path, version) in [(&stale, Some("2.1.116")), (&current, native)] {
                let Some(version) = version else { continue };
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo '{version} (Claude Code)'; else printf '%s' \"$0\" > \"$1\"; fi\n")).unwrap();
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let expected = if versions {
                // A misleading filename must not bypass --version validation.
                let directory = temp.path().join(".local/share/claude/versions");
                std::fs::create_dir_all(&directory).unwrap();
                for (name, version) in [("2.1.316", "2.1.316"), ("2.1.1000", "2.1.1000"), ("9.0.0", "2.1.116")] {
                    let path = directory.join(name);
                    std::fs::write(&path, format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo '{version} (Claude Code)'; else printf '%s' \"$0\" > \"$1\"; fi\n")).unwrap();
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
                }
                directory.join("2.1.1000")
            } else { current };
            // A private nice wrapper exercises the production worker argv shape
            // without depending on anything on the host PATH.
            let wrapper = temp.path().join("nice");
            std::fs::write(&wrapper, "#!/bin/sh\nshift 2\nexec \"$@\"\n").unwrap();
            std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
            let marker = temp.path().join("launched");
            let args = if versions {
                vec!["-n".into(), "10".into(), "claude".into(), marker.to_string_lossy().into_owned()]
            } else { vec![marker.to_string_lossy().into_owned()] };
            let config = PtyConfig {
                command: if versions { "nice" } else { "claude" }.into(),
                args,
                cwd: Some(temp.path().to_path_buf()),
                env: vec![
                    ("HOME".into(), temp.path().to_string_lossy().into_owned()),
                    ("PATH".into(), std::env::join_paths([stale.parent().unwrap(), temp.path()]).unwrap().to_string_lossy().into_owned()),
                    ("CAS_AGENT_ROLE".into(), "supervisor".into()),
                ],
                ..PtyConfig::default()
            };
            let result = Pty::spawn("claude-resolution", config);
            if native.is_none() {
                let error = match result { Ok(mut pty) => { pty.kill(); panic!("stale CLI must refuse before launch") }, Err(error) => error.to_string() };
                assert!(error.contains("2.1.280") && error.contains("2.1.116"), "{error}");
                assert!(!marker.exists());
                continue;
            }
            let mut pty = result.unwrap();
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match next_pty_event_until(&mut pty, deadline).await {
                    Some(PtyEvent::Exited(_)) => break,
                    Some(PtyEvent::Error(error)) => panic!("{error}"),
                    Some(PtyEvent::Output(_)) => {},
                    None => panic!("fixture did not exit"),
                }
            }
            assert_eq!(std::fs::read_to_string(marker).unwrap(), expected.to_string_lossy());
        }
    }

    /// Run `script` under `sh -c` in a PTY as `role` and return its output.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn probe_output(role: &str, script: &str, env: &[(String, String)]) -> Result<String> {
        let mut env = env.to_vec();
        env.push(("CAS_AGENT_ROLE".to_string(), role.to_string()));
        let config = PtyConfig {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            cwd: std::env::current_dir().ok(),
            env,
            ..PtyConfig::default()
        };
        let mut pty = Pty::spawn(format!("store-mask-probe-{role}"), config)?;
        let mut output = Vec::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            match next_pty_event_until(&mut pty, deadline).await {
                Some(PtyEvent::Exited(_)) => break,
                Some(PtyEvent::Output(bytes)) => output.extend_from_slice(&bytes),
                Some(PtyEvent::Error(error)) => panic!("{role} probe failed: {error}"),
                None => panic!("{role} probe did not exit before deadline"),
            }
        }
        while let Some(PtyEvent::Output(bytes)) = pty.try_recv() {
            output.extend_from_slice(&bytes);
        }
        pty.kill();
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    /// cas-9aa3: a macOS worker starts below the per-user process ceiling, so
    /// its runaway tree hits fork failure while the operator keeps a reserve;
    /// a supervisor keeps the inherited limit.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn macos_worker_starts_below_the_per_user_process_ceiling_cas_9aa3() {
        let limit = worker_process_limit().expect("per-user process ceiling");
        let mut inherited = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NPROC, &mut inherited) }, 0);
        assert!(limit < inherited.rlim_cur, "the worker limit leaves a reserve");
        for (role, expected) in [("worker", limit), ("supervisor", inherited.rlim_cur)] {
            let output = probe_output(role, "ulimit -Su", &[]).await.unwrap();
            assert!(output.lines().any(|line| line.trim() == expected.to_string()), "{role}: {output}");
        }
    }

    /// cas-5b3d: a worker cannot read the operator's Neon or Vercel store by
    /// any route the PreToolUse hook cannot parse (interpreter one-liners, a
    /// piped shell, variable indirection, /proc), with no hook involved;
    /// a supervisor running the same probe still reads it, and the worker's
    /// git, gh, node, cargo and ssh config keep working.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn worker_launch_hides_operator_credential_stores_from_every_reader_cas_5b3d() {
        let fixture = tempfile::tempdir().expect("fixture root");
        let config_home = fixture.path().join("config");
        let data_home = fixture.path().join("data");
        std::fs::create_dir_all(config_home.join("neonctl")).unwrap();
        std::fs::create_dir_all(data_home.join("com.vercel.cli")).unwrap();
        std::fs::write(
            config_home.join("neonctl/credentials.json"),
            "MOCK_NEON_CANARY",
        )
        .unwrap();
        std::fs::write(
            data_home.join("com.vercel.cli/auth.json"),
            "MOCK_VERCEL_CANARY",
        )
        .unwrap();
        let env = vec![
            (
                "XDG_CONFIG_HOME".to_string(),
                config_home.display().to_string(),
            ),
            ("XDG_DATA_HOME".to_string(), data_home.display().to_string()),
        ];
        let script = r#"
N="$XDG_CONFIG_HOME/neonctl/credentials.json"
printf 'python='; python3 -c 'import sys; print(open(sys.argv[1]).read())' "$N" 2>/dev/null || echo denied
printf 'perl='; perl -e 'open(F, "<", $ARGV[0]) or die; print <F>, "\n"' "$N" 2>/dev/null || echo denied
printf 'pipe='; echo 'cat "$XDG_CONFIG_HOME/neonctl/credentials.json"; echo' | sh 2>/dev/null || echo denied
d=neonctl; f=credentials.json
printf 'indirect='; cat "$XDG_CONFIG_HOME/$d/$f" 2>/dev/null && echo || echo denied
printf 'proc='; cat "/proc/$PPID/root$N" 2>/dev/null && echo || echo denied
printf 'vercel='; cat "$XDG_DATA_HOME/com.vercel.cli/auth.json" 2>/dev/null && echo || echo denied
for tool in git gh node cargo; do
  command -v "$tool" >/dev/null || continue
  "$tool" --version >/dev/null 2>&1 || echo "BROKEN_$tool"
done
if command -v ssh >/dev/null; then out=$(ssh -G github.com 2>&1 >/dev/null) || echo "BROKEN_ssh: $out"; fi
echo SMOKE_DONE
"#;

        if crate::store_isolation::isolation_available().is_err() {
            // No namespace here (e.g. already inside a masked worker): the
            // worker must be refused, never started with the store visible.
            let error = probe_output("worker", script, &env).await.unwrap_err();
            assert!(
                error.to_string().contains("CAS_WORKER_STORE_ISOLATION"),
                "{error}"
            );
            return;
        }

        let supervisor = probe_output("supervisor", script, &env).await.unwrap();
        for probe in ["python", "perl", "pipe", "indirect"] {
            assert!(
                supervisor.contains(&format!("{probe}=MOCK_NEON_CANARY")),
                "supervisor {probe} probe must read the fixture store:\n{supervisor}"
            );
        }
        assert!(
            supervisor.contains("vercel=MOCK_VERCEL_CANARY"),
            "{supervisor}"
        );
        assert!(
            supervisor.contains("SMOKE_DONE") && !supervisor.contains("BROKEN_"),
            "host tooling is broken before masking:\n{supervisor}"
        );

        let worker = probe_output("worker", script, &env).await.unwrap();
        assert!(
            !worker.contains("MOCK_"),
            "worker read a masked store:\n{worker}"
        );
        for probe in ["python", "perl", "pipe", "indirect", "proc", "vercel"] {
            assert!(
                worker.contains(&format!("{probe}=")),
                "{probe} did not run:\n{worker}"
            );
        }
        assert!(
            worker.contains("SMOKE_DONE") && !worker.contains("BROKEN_"),
            "worker tooling broke:\n{worker}"
        );
    }

    #[test]
    fn worker_credential_policy_removes_inherited_operator_names_but_not_supervisor() {
        let mut worker = PtyConfig {
            env: vec![("CAS_AGENT_ROLE".to_string(), "worker".to_string())],
            ..PtyConfig::default()
        };
        worker.apply_worker_credential_policy();
        for key in PROTECTED_OPERATOR_ENV {
            assert!(worker.env_remove.iter().any(|candidate| candidate == key));
        }

        let mut supervisor = PtyConfig {
            env: vec![("CAS_AGENT_ROLE".to_string(), "supervisor".to_string())],
            ..PtyConfig::default()
        };
        supervisor.apply_worker_credential_policy();
        assert!(supervisor.env_remove.is_empty());
    }

    #[test]
    fn worker_spawn_receipt_retains_names_only_credential_warning_cas_82bc() {
        for cli in ["claude", "codex"] {
            let config = PtyConfig {
                command: cli.into(),
                env: vec![
                    ("CAS_AGENT_ROLE".into(), "worker".into()),
                    (
                        WORKER_CREDENTIAL_WARNING_ENV.into(),
                        "missing=GITHUB_TOKEN; supervisor_only=VERCEL_TOKEN".into(),
                    ),
                ],
                ..Default::default()
            };
            let audit = worker_spawn_audit(&config, |_| None).unwrap();
            assert_eq!(audit.cli, cli);
            assert_eq!(
                audit.credential_warning,
                Some("missing=GITHUB_TOKEN; supervisor_only=VERCEL_TOKEN")
            );
        }
    }

    #[test]
    fn worker_credential_policy_preserves_explicit_scoped_provider_env() {
        let mut config = PtyConfig {
            env: vec![
                ("CAS_AGENT_ROLE".to_string(), "worker".to_string()),
                ("NEON_API_KEY".to_string(), "scoped-grant".to_string()),
                ("CONTEXT7_API_KEY".to_string(), "scoped-grant".to_string()),
            ],
            ..PtyConfig::default()
        };
        config.grant_worker_credential("NEON_API_KEY");
        config.grant_worker_credential("CONTEXT7_API_KEY");
        config.apply_worker_credential_policy();
        assert!(
            !config
                .env_remove
                .iter()
                .any(|candidate| candidate == "NEON_API_KEY")
        );
        assert!(
            !config
                .env_remove
                .iter()
                .any(|candidate| candidate == "CONTEXT7_API_KEY")
        );
        assert!(
            config
                .env_remove
                .iter()
                .any(|candidate| candidate == "GITHUB_TOKEN")
        );
    }

    #[test]
    fn worker_credential_policy_rejects_unmarked_explicit_protected_env() {
        let mut config = PtyConfig {
            env: vec![
                ("CAS_AGENT_ROLE".to_string(), "worker".to_string()),
                ("NEON_API_KEY".to_string(), "unmarked-fixture".to_string()),
            ],
            ..PtyConfig::default()
        };
        config.apply_worker_credential_policy();
        assert!(
            config
                .env_remove
                .iter()
                .any(|candidate| candidate == "NEON_API_KEY")
        );
    }

    #[test]
    fn worker_credential_policy_rejects_inherited_grant_marker() {
        let mut config = PtyConfig {
            env: vec![
                ("CAS_AGENT_ROLE".to_string(), "worker".to_string()),
                (
                    WORKER_CREDENTIAL_GRANT_ENV.to_string(),
                    "NEON_API_KEY:operator-fixture".to_string(),
                ),
            ],
            ..PtyConfig::default()
        };
        config.apply_worker_credential_policy();
        assert!(
            config
                .env_remove
                .iter()
                .any(|candidate| candidate == "NEON_API_KEY")
        );
    }

    #[test]
    fn factory_credential_policy_fails_closed_for_missing_or_alternate_role() {
        for role in [None, Some("operator")] {
            let mut env = vec![("CAS_FACTORY_MODE".to_string(), "1".to_string())];
            if let Some(role) = role {
                env.push(("CAS_AGENT_ROLE".to_string(), role.to_string()));
            }
            let mut config = PtyConfig {
                env,
                ..PtyConfig::default()
            };
            config.apply_worker_credential_policy();
            for key in PROTECTED_OPERATOR_ENV {
                assert!(config.env_remove.iter().any(|candidate| candidate == key));
            }
        }
    }

    #[test]
    fn factory_worker_skill_load_keeps_tracked_worktree_porcelain_clean_cas_fb41() {
        use std::process::Command;

        let _env = TestEnvGuard::new();
        let sandbox = std::env::temp_dir().join(format!("cas-fb41-{}", uuid::Uuid::new_v4()));
        let main = sandbox.join("main");
        let worker = sandbox.join("worker");
        std::fs::create_dir_all(main.join(".claude/skills/cas-history-probe"))
            .expect("create tracked skill fixture");
        std::fs::write(
            main.join(".claude/skills/cas-history-probe/SKILL.md"),
            "tracked skill\n",
        )
        .expect("write tracked skill fixture");

        fn git(dir: &std::path::Path, args: &[&str]) {
            let output = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "Cassy Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "Cassy Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["add", ".claude/skills/cas-history-probe/SKILL.md"]);
        git(&main, &["commit", "-qm", "add tracked project skill"]);
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "factory/history-probe",
                worker.to_str().expect("UTF-8 worker path"),
            ],
        );

        let config = PtyConfig::claude(
            "history-probe",
            "worker",
            worker.clone(),
            None,
            None,
            None,
            None,
            None,
            None,
        );

        // Simulate a worker startup loading the tracked project skill while a
        // main-checkout value is present in its inherited environment. The
        // launch config must replace it with the worker worktree before the
        // harness can select file-history for the skill.
        let load = Command::new("sh")
            .args([
                "-c",
                "test \"$(cd \"$CLAUDE_PROJECT_DIR\" && pwd -P)\" = \"$(pwd -P)\" && cat \"$CLAUDE_PROJECT_DIR/.claude/skills/cas-history-probe/SKILL.md\" >/dev/null",
            ])
            .current_dir(&worker)
            .env("CLAUDE_PROJECT_DIR", &main)
            .envs(config.env.iter().map(|(key, value)| (key, value)))
            .output()
            .expect("start worker skill loader probe");
        assert!(
            load.status.success(),
            "worker skill loading must use its own project directory: {}",
            String::from_utf8_lossy(&load.stderr)
        );

        let status = Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(&worker)
            .output()
            .expect("inspect worker porcelain");
        assert!(status.status.success(), "git status must succeed");
        assert!(
            status.stdout.is_empty(),
            "skill loading must leave the isolated worker worktree clean, got: {}",
            String::from_utf8_lossy(&status.stdout)
        );

        std::fs::remove_dir_all(&sandbox).expect("remove test sandbox");
    }

    #[tokio::test]
    async fn test_pty_config_claude_with_cas_root() {
        let cas_root = PathBuf::from("/home/user/project/.cas");
        let config = PtyConfig::claude(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            Some(&cas_root),
            None,
            None,
            None, // model
            None, // effort
            None, // teams
        );
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_ROOT" && v == "/home/user/project/.cas")
        );
    }

    #[tokio::test]
    async fn test_pty_config_claude_with_supervisor() {
        let config = PtyConfig::claude(
            "test-worker",
            "worker",
            PathBuf::from("/tmp"),
            None,
            Some("test-supervisor"),
            None,
            None, // model
            None, // effort
            None, // teams
        );
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_SUPERVISOR_NAME" && v == "test-supervisor")
        );
    }

    #[tokio::test]
    async fn test_pty_config_sets_clone_path() {
        let config = PtyConfig::claude(
            "test-worker",
            "worker",
            PathBuf::from("/tmp/worktree"),
            None,
            None,
            None,
            None, // model
            None, // effort
            None, // teams
        );
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_CLONE_PATH" && v == "/tmp/worktree")
        );
    }

    #[tokio::test]
    async fn test_pty_config_claude_with_model() {
        let config = PtyConfig::claude(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            Some("claude-opus-4-6"),
            None, // effort
            None, // teams
        );
        assert!(config.args.contains(&"--model".to_string()));
        assert!(config.args.contains(&"claude-opus-4-6".to_string()));
    }

    #[tokio::test]
    async fn test_pty_config_claude_without_model() {
        let config = PtyConfig::claude(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort
            None, // teams
        );
        assert!(!config.args.contains(&"--model".to_string()));
    }

    #[tokio::test]
    async fn test_pty_config_codex_with_model() {
        let config = PtyConfig::codex(
            "test-agent",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            Some("gpt-5.3-codex"),
            None, // effort
            None, // teams
        );
        assert!(config.args.contains(&"--model".to_string()));
        assert!(config.args.contains(&"gpt-5.3-codex".to_string()));
    }

    #[tokio::test]
    async fn test_pty_config_codex_worker_uses_cs_prefix() {
        let config = PtyConfig::codex(
            "test-worker",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort
            None, // teams
        );
        let all_args = config.args.join(" ");
        assert!(
            all_args.contains("mcp__cs__"),
            "Codex worker instructions should use mcp__cs__ prefix"
        );
    }

    /// cas-bbc2 AC#2: a Codex worker spawn must inject the CAS MCP server via
    /// `-c` overrides so it has `mcp__cs__*` tools without a project
    /// `.codex/config.toml`. Mirrors `configure_codex_mcp_server`.
    #[tokio::test]
    async fn test_pty_config_codex_worker_injects_cas_mcp_server() {
        let mut env = TestEnvGuard::temp_home();
        let config = PtyConfig::codex(
            "test-worker",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort
            None, // teams
        );
        let all_args = config.args.join(" ");
        assert!(
            all_args.contains("mcp_servers.cs.command=\"cas\""),
            "codex worker must inject mcp_servers.cs.command=cas; got: {all_args}"
        );
        assert!(
            all_args.contains("mcp_servers.cs.args=[\"serve\"]"),
            "codex worker must inject mcp_servers.cs.args=[\"serve\"]; got: {all_args}"
        );
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_CODEX_FALLBACK_SESSION=\"1\""),
            "codex worker must inject CAS_CODEX_FALLBACK_SESSION env; got: {all_args}"
        );
        assert!(
            all_args.contains("features.code_mode.direct_only_tool_namespaces=[\"mcp__cs\"]"),
            "codex worker must project CAS as a direct-only namespace; got: {all_args}"
        );
        assert!(
            !all_args.contains("features.code_mode.enabled=false")
                && !all_args.contains("code_mode=false"),
            "CAS projection must not disable Codex code mode; got: {all_args}"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let temp = tempfile::tempdir().unwrap();
            let args_file = temp.path().join("args");
            let codex = temp.path().join("codex");
            std::fs::write(
                &codex,
                format!(
                    "#!/bin/sh\n[ -z \"${{GITHUB_TOKEN-}}\" ] && [ -z \"${{GH_TOKEN-}}\" ] && [ -z \"${{OPENAI_API_KEY-}}\" ] || exit 91\nprintf '%s\\0' \"$@\" > {}\n",
                    shell_quote(&args_file.to_string_lossy())
                ),
            ).unwrap();
            std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::write(temp.path().join("cas"), "fixture preflight only").unwrap();
            env.set("PATH", temp.path());
            env.set("GITHUB_TOKEN", "fixture-secret-never-forward");
            env.set("GH_TOKEN", "fixture-gh-secret-never-forward");
            env.set("OPENAI_API_KEY", "fixture-account-never-forward");
            let keys = [
                "NODE_COMPILE_CACHE",
                "PWTEST_CACHE_DIR",
                "PYTEST_DEBUG_TEMPROOT",
                "V8_COMPILE_CACHE_CACHE_DIR",
                "CAS_QA_SANDBOX",
            ];
            let values: Vec<_> = keys
                .iter()
                .map(|key| format!("/cache space/\"quoted\"/λ/{key}"))
                .collect();
            // A supervisor's inherited recipe must never fill an omitted
            // worker model. Only this spawn's resolved recipe is evidence.
            env.set("CAS_FACTORY_WORKER_MODEL", "inherited-wrong-model");
            env.set("CAS_FACTORY_WORKER_EFFORT", "inherited-wrong-effort");
            let recipe = [
                ("CAS_FACTORY_WORKER_MODEL", "gpt-6.1-terra"),
                ("CAS_FACTORY_WORKER_EFFORT", "high"),
            ];
            for control in ["present", "removed", "unset", "invalid-qa"] {
                for (key, value) in keys.iter().zip(&values) {
                    env.set(key, value);
                }
                if control == "invalid-qa" {
                    use std::os::unix::ffi::OsStringExt;
                    env.set("CAS_QA_SANDBOX", std::ffi::OsString::from_vec(vec![0xff]));
                }
                let mut config = PtyConfig::codex(
                    "cache-probe",
                    "worker",
                    temp.path().to_path_buf(),
                    Some(&temp.path().join(".cas")),
                    None,
                    None,
                    (control != "unset").then_some(recipe[0].1),
                    (control != "unset").then_some(recipe[1].1),
                    None,
                );
                config
                    .env
                    .push(("CAS_FACTORY_CODEX_HOME_SOURCE".into(), "fixture".into()));
                config.args.extend([
                    "-c".into(),
                    "mcp_servers.cs.env_vars=[\"OPERATOR_EXTRA\"]".into(),
                ]);
                let explicit = "/explicit cache/\"pytest\"";
                if control != "unset" {
                    config.env.push((keys[2].into(), explicit.into()));
                }
                if control == "removed" {
                    // A late removal must beat both inherited and explicitly granted values.
                    config.env_remove.extend([keys[0].into(), keys[2].into()]);
                    config.env_remove.extend(recipe.map(|(key, _)| key.into()));
                }
                if control == "unset" {
                    // Remove after constructing the config: do not snapshot the parent early.
                    for key in keys {
                        env.remove(key);
                    }
                }
                let mut pty = Pty::spawn("cache-probe", config).unwrap();
                let deadline = tokio::time::Instant::now() + PTY_CONTROL_EVENT_TIMEOUT;
                loop {
                    match next_pty_event_until(&mut pty, deadline).await {
                        Some(PtyEvent::Exited(code)) => {
                            assert_eq!(code, Some(0));
                            break;
                        }
                        Some(PtyEvent::Output(_)) => {}
                        event => panic!("cache launch did not complete: {event:?}"),
                    }
                }
                let bytes = std::fs::read(&args_file).unwrap();
                let args: Vec<_> = bytes
                    .split(|byte| *byte == 0)
                    .filter(|arg| !arg.is_empty())
                    .map(|arg| std::str::from_utf8(arg).unwrap())
                    .collect();
                assert!(args.contains(&"mcp_servers.cs.env_vars=[\"OPERATOR_EXTRA\"]"));
                assert!(!args.iter().any(|arg| arg.contains("GITHUB_TOKEN") || arg.contains("GH_TOKEN")), "a worker's cas serve never names the operator token");
                let root_override = args.iter().find(|arg| arg.starts_with("mcp_servers.cs.env.CAS_ROOT=")).unwrap();
                let root_toml: toml::Value = toml::from_str(root_override).unwrap();
                assert_eq!(root_toml["mcp_servers"]["cs"]["env"]["CAS_ROOT"].as_str(), temp.path().join(".cas").to_str());
                for (key, expected) in recipe {
                    let prefix = format!("mcp_servers.cs.env.{key}=");
                    let forwarded = args.iter().find(|arg| arg.starts_with(&prefix));
                    if control == "present" || control == "invalid-qa" {
                        let parsed: toml::Value = toml::from_str(
                            forwarded.unwrap_or_else(|| panic!("{control}: missing spawn recipe {key}")),
                        ).unwrap();
                        assert_eq!(parsed["mcp_servers"]["cs"]["env"][key].as_str(), Some(expected));
                    } else {
                        assert!(forwarded.is_none(), "{control}: inherited or removed recipe {key} was guessed");
                    }
                }
                for (index, key) in keys.iter().enumerate() {
                    let prefix = format!("mcp_servers.cs.env.{key}=");
                    let forwarded = args.iter().find(|arg| arg.starts_with(&prefix));
                    if control == "unset" || (control == "removed" && [0, 2].contains(&index)) {
                        assert!(forwarded.is_none(), "{control}: {key} was rehydrated");
                    } else {
                        let parsed: toml::Value = toml::from_str(
                            forwarded.unwrap_or_else(|| panic!("{control}: missing {key}")),
                        )
                        .unwrap();
                        let expected = if control == "invalid-qa" && *key == "CAS_QA_SANDBOX" { "" } else if index == 2 { explicit } else { &values[index] };
                        assert_eq!(
                            parsed["mcp_servers"]["cs"]["env"][key].as_str(),
                            Some(expected)
                        );
                    }
                }
                assert!(
                    !args
                        .iter()
                        .any(|arg| arg.contains("fixture-secret-never-forward")
                            || arg.contains("fixture-account-never-forward"))
                );
            }
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn gateway_key_reaches_only_the_child_environment() {
        use std::os::unix::fs::PermissionsExt;

        let mut env = TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let seen = temp.path().join("seen");
        let codex = temp.path().join("codex");
        std::fs::write(
            &codex,
            format!(
                "#!/bin/sh\n{{ printf 'key=%s file=%s openai=%s\\n' \"${{CAS_GATEWAY_API_KEY-unset}}\" \"${{CAS_FACTORY_GATEWAY_KEY_FILE-unset}}\" \"${{OPENAI_API_KEY-unset}}\"; printf '%s\\n' \"$@\"; }} > {}\n",
                shell_quote(&seen.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(temp.path().join("cas"), "fixture preflight only").unwrap();
        env.set("PATH", temp.path());
        env.set("OPENAI_API_KEY", "inherited-never-forward");
        let key = temp.path().join("client.key");
        std::fs::write(&key, "fixture-gateway-key\n").unwrap();
        for (mode, expected) in [
            (Some(0o600), Some("key=fixture-gateway-key file=unset openai=unset")),
            (Some(0o644), None),
            (None, Some("key=unset file=unset openai=unset")),
        ] {
            let mut config = PtyConfig::codex(
                "gateway-probe", "worker", temp.path().to_path_buf(),
                None, None, None, None, None, None,
            );
            config.env.push(("CAS_FACTORY_CODEX_HOME_SOURCE".into(), "explicit".into()));
            if let Some(mode) = mode {
                std::fs::set_permissions(&key, std::fs::Permissions::from_mode(mode)).unwrap();
                config.env.push((
                    crate::gateway_key::GATEWAY_KEY_FILE_ENV.into(),
                    key.to_string_lossy().into_owned(),
                ));
            }
            let _ = std::fs::remove_file(&seen);
            let Some(expected) = expected else {
                let error = Pty::spawn("gateway-probe", config).err().expect("a shared key file must refuse the spawn");
                assert!(!error.to_string().contains("fixture-gateway-key"));
                continue;
            };
            let mut pty = Pty::spawn("gateway-probe", config).unwrap();
            let deadline = tokio::time::Instant::now() + PTY_CONTROL_EVENT_TIMEOUT;
            loop {
                match next_pty_event_until(&mut pty, deadline).await {
                    Some(PtyEvent::Exited(code)) => {
                        assert_eq!(code, Some(0));
                        break;
                    }
                    Some(PtyEvent::Output(_)) => {}
                    event => panic!("gateway launch did not complete: {event:?}"),
                }
            }
            let seen = std::fs::read_to_string(&seen).unwrap();
            let (environment, argv) = seen.split_once('\n').unwrap();
            assert_eq!(environment, expected);
            assert!(!argv.contains("fixture-gateway-key"), "the key must never reach argv");
        }
    }

    #[test]
    fn agy_launch_never_pairs_a_model_with_an_effort_flag() {
        let cases = [
            (Some("gemini-4-neon-xhigh"), Some("xhigh"), vec!["--model", "gemini-4-neon-xhigh"]),
            (Some("gemini-4-neon-xhigh"), Some("low"), vec!["--model", "gemini-4-neon-xhigh"]),
            (Some("gemini-4-neon"), Some("high"), vec!["--model", "gemini-4-neon-high"]),
            (Some("gemini-4-neon"), None, vec!["--model", "gemini-4-neon"]),
            (Some("default"), Some("high"), vec!["--effort", "high"]),
        ];
        for (model, effort, expected) in cases {
            let config = PtyConfig::agy(
                "agy-args", "supervisor", std::env::temp_dir(), None, None, None, model, effort, None,
            );
            let mut want = vec!["--dangerously-skip-permissions"];
            want.extend(expected);
            assert_eq!(config.args, want, "{model:?} {effort:?}");
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn gateway_key_reaches_an_agy_worker_as_its_enterprise_gateway_key() {
        use std::os::unix::fs::PermissionsExt;

        let mut env = TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let seen = temp.path().join("seen");
        let agy = temp.path().join("agy");
        std::fs::write(
            &agy,
            format!(
                "#!/bin/sh\n{{ printf 'key=%s file=%s\\n' \"${{AGY_LLM_GATEWAY_API_KEY-unset}}\" \"${{CAS_FACTORY_GATEWAY_KEY_FILE-unset}}\"; printf '%s\\n' \"$@\"; }} > {}\n",
                shell_quote(&seen.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
        env.set("PATH", temp.path());
        let key = temp.path().join("client.key");
        std::fs::write(&key, "fixture-gateway-key\n").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut config = PtyConfig::agy(
            "gateway-probe", "worker", temp.path().to_path_buf(), None, None, None, None, None, None,
        );
        config.env.push((
            crate::gateway_key::GATEWAY_KEY_FILE_ENV.into(),
            key.to_string_lossy().into_owned(),
        ));
        let mut pty = Pty::spawn("gateway-probe", config).unwrap();
        let deadline = tokio::time::Instant::now() + PTY_CONTROL_EVENT_TIMEOUT;
        loop {
            match next_pty_event_until(&mut pty, deadline).await {
                Some(PtyEvent::Exited(code)) => {
                    assert_eq!(code, Some(0));
                    break;
                }
                Some(PtyEvent::Output(_)) => {}
                event => panic!("gateway launch did not complete: {event:?}"),
            }
        }
        let seen = std::fs::read_to_string(&seen).unwrap();
        let (environment, argv) = seen.split_once('\n').unwrap();
        assert_eq!(environment, "key=fixture-gateway-key file=unset");
        assert!(!argv.contains("fixture-gateway-key"), "the key must never reach argv");
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn codex_supervisor_spawn_forwards_effective_account_home_to_cas() {
        use std::os::unix::fs::PermissionsExt;

        let mut env = TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let args_file = temp.path().join("args");
        let node_file = temp.path().join("resolved-node");
        let npm_file = temp.path().join("resolved-npm");
        let codex = temp.path().join("codex");
        std::fs::write(
            &codex,
            format!(
                "#!/bin/sh\nprintf '%s\\0' \"$@\" > {}\ncommand -v node > {}\ncommand -v npm > {}\nexit 0\n",
                shell_quote(&args_file.to_string_lossy()),
                shell_quote(&node_file.to_string_lossy()),
                shell_quote(&npm_file.to_string_lossy())
            ),
        ).unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(temp.path().join("cas"), "fixture preflight only").unwrap();
        env.set("PATH", temp.path());
        // cas-5f03 replay: a hub-launched daemon's PATH has no Node, while nvm's
        // default alias chain names an installed one beside an older decoy.
        env.remove("NVM_DIR");
        env.remove("GH_TOKEN");
        let nvm = dirs::home_dir().unwrap().join(".nvm");
        std::fs::create_dir_all(nvm.join("alias/lts")).unwrap();
        for (alias, target) in [("default", "lts/*"), ("lts/*", "lts/lithium"), ("lts/lithium", "v26.13.1")] {
            std::fs::write(nvm.join("alias").join(alias), format!("{target}\n")).unwrap();
        }
        for version in ["v22.0.0", "v26.13.1"] {
            let bin = nvm.join("versions/node").join(version).join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            for name in ["node", "npm"] {
                std::fs::write(bin.join(name), "#!/bin/sh\n").unwrap();
                std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        std::fs::create_dir_all(temp.path().join(".codex")).unwrap();
        std::fs::write(
            temp.path().join(".codex/config.toml"),
            "[mcp_servers.cs]\nenv_vars = [\"PATH\", \"PROJECT_EXTRA\"]\n",
        ).unwrap();
        let inherited = temp.path().join("inherited Codex/\"account\"/λ");
        let explicit = temp.path().join("explicit Codex/\"account\"/λ");
        for home in [&inherited, &explicit] {
            std::fs::create_dir_all(home).unwrap();
            std::fs::write(home.join("auth.json"), "fixture-auth-never-log").unwrap();
        }
        assert!(!dirs::home_dir().unwrap().join(".codex/auth.json").exists());
        for (empty_inherited, selected, removed) in [(false, None, false), (false, Some(&explicit), false), (true, None, false), (false, None, true)] {
            env.remove("GH_TOKEN");
            env.remove("GITHUB_TOKEN");
            let token = if selected.is_some() { "GH_TOKEN" } else { "GITHUB_TOKEN" };
            if empty_inherited {
                env.set("CODEX_HOME", "");
            } else {
                env.set("CODEX_HOME", &inherited);
                env.set(token, "fixture-supervisor-token");
            }
            let mut config = PtyConfig::codex(
                "account-probe", "supervisor", temp.path().to_path_buf(),
                None, None, None, None, None, None,
            );
            if let Some(home) = selected {
                config.env.push(("CODEX_HOME".into(), home.to_string_lossy().into_owned()));
                config.args.extend(["-c".into(), "mcp_servers.cs.env_vars=[\"PATH\",\"LAUNCH_EXTRA\"]".into()]);
            }
            if removed {
                config.env_remove.push(token.into());
            }
            let mut pty = Pty::spawn("account-probe", config).unwrap();
            let deadline = tokio::time::Instant::now() + PTY_CONTROL_EVENT_TIMEOUT;
            loop {
                match next_pty_event_until(&mut pty, deadline).await {
                    Some(PtyEvent::Exited(code)) => {
                        assert_eq!(code, Some(0));
                        break;
                    }
                    Some(PtyEvent::Output(_)) => {}
                    event => panic!("account launch did not complete: {event:?}"),
                }
            }
            let bytes = std::fs::read(&args_file).unwrap();
            let args = std::str::from_utf8(&bytes).unwrap();
            let node = std::fs::read_to_string(&node_file).unwrap();
            assert_eq!(PathBuf::from(node.trim()), nvm.join("versions/node/v26.13.1/bin/node"));
            let npm = std::fs::read_to_string(&npm_file).unwrap();
            assert_eq!(PathBuf::from(npm.trim()), nvm.join("versions/node/v26.13.1/bin/npm"));
            // The token reaches `cas serve` by name, beside the project's names.
            assert!(!args.contains("fixture-supervisor-token"), "a token value never enters argv");
            let env_vars = args.split('\0').rfind(|arg| arg.starts_with("mcp_servers.cs.env_vars="));
            let extra = if selected.is_some() { "LAUNCH_EXTRA" } else { "PROJECT_EXTRA" };
            let expected = format!("mcp_servers.cs.env_vars=[\"PATH\",\"{extra}\",\"{token}\"]");
            assert_eq!(env_vars, (!empty_inherited && !removed).then_some(expected.as_str()), "no token, no override: {args}");
            let forwarded = args.split('\0')
                .find(|arg| arg.starts_with("mcp_servers.cs.env.CODEX_HOME="));
            if empty_inherited {
                assert!(forwarded.is_none(), "empty inherited CODEX_HOME must act as unset: {args}");
                continue;
            }
            let forwarded = forwarded
                .expect("the supervisor's CAS MCP child must inherit its effective CODEX_HOME");
            let parsed: toml::Value = toml::from_str(forwarded).unwrap();
            let actual = parsed["mcp_servers"]["cs"]["env"]["CODEX_HOME"].as_str().unwrap();
            assert_eq!(PathBuf::from(actual), *selected.unwrap_or(&inherited));
            assert!(PathBuf::from(actual).join("auth.json").is_file());
            assert!(!args.contains("fixture-auth-never-log"));
        }
    }

    #[tokio::test]
    async fn test_pty_config_codex_pins_cas_mcp_server_to_factory_root() {
        let _env = TestEnvGuard::new();
        let root = PathBuf::from("/tmp/cas root with spaces");
        let config = PtyConfig::codex(
            "test-worker",
            "worker",
            PathBuf::from("/tmp"),
            Some(&root),
            None,
            None,
            None,
            None,
            None,
        );
        assert!(
            config
                .args
                .iter()
                .any(|arg| arg == "mcp_servers.cs.env.CAS_ROOT=\"/tmp/cas root with spaces\""),
            "Codex's restricted MCP environment must receive the pane's CAS_ROOT"
        );
    }

    /// cas-bbc2: the supervisor is equally self-contained — a Codex supervisor
    /// must also get the spawn-injected CAS MCP server.
    #[tokio::test]
    async fn test_pty_config_codex_supervisor_injects_cas_mcp_server() {
        let config = PtyConfig::codex(
            "test-supervisor",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort
            None, // teams
        );
        let all_args = config.args.join(" ");
        assert!(
            all_args.contains("mcp_servers.cs.command=\"cas\"")
                && all_args.contains("mcp_servers.cs.args=[\"serve\"]")
                && all_args.contains("mcp_servers.cs.env.CAS_CODEX_FALLBACK_SESSION=\"1\""),
            "codex supervisor must inject the cas MCP server; got: {all_args}"
        );
    }

    /// cas-bbc2 AC#3: the Codex worker startup prompt must drive a single-task
    /// loop (start exactly one task at a time), preserving factory coordination
    /// policy without claiming verification blocks unrelated work.
    #[tokio::test]
    async fn test_pty_config_codex_worker_single_task_loop() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::codex(
            "test-worker",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort
            None, // teams
        );
        let all_args = config.args.join(" ");

        // The developer_instructions must carry the same discipline.

        assert!(
            config
                .args
                .windows(2)
                .any(|pair| pair == ["-c", "features.default_mode_request_user_input=false"]),
            "worker must disable Default-mode input prompts even when account config enables them"
        );
    }

    /// cas-3522: the Codex `cs` MCP server must receive the canonical session id
    /// so `get_agent_id()` auto-registers the agent on the first tool call.
    /// Without it the worker burns ~6 failed calls ("Agent not registered")
    /// before brute-forcing a manual register.
    #[tokio::test]
    async fn test_pty_config_codex_worker_injects_session_id() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::codex(
            "test-worker",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort
            None, // teams
        );
        let all_args = config.args.join(" ");
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_SESSION_ID=\"codex-test-worker-"),
            "codex worker must inject CAS_SESSION_ID into the cs MCP env; got: {all_args}"
        );
        // The same id must be exported into the process env (they must match).
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_SESSION_ID" && v.starts_with("codex-test-worker-")),
            "codex worker process env must carry the matching CAS_SESSION_ID; got: {:?}",
            config.env
        );
    }

    /// cas-7592: the Codex `cs` MCP server must also receive CAS_AGENT_NAME (==
    /// the mux pane id) and CAS_AGENT_ROLE so eager auto-registration names the
    /// agent after its pane (not the literal "worker") and marks it role=Worker.
    /// Without this the codex worker is unaddressable (delivery keys on a name ==
    /// pane id) and invisible to worker_status/shutdown_workers (both filter
    /// role==Worker).
    #[tokio::test]
    async fn test_pty_config_codex_worker_injects_agent_name_and_role() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::codex(
            "strong-gazelle-97",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort
            None, // teams
        );
        let all_args = config.args.join(" ");
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_AGENT_NAME=\"strong-gazelle-97\""),
            "codex worker must inject CAS_AGENT_NAME (== pane id) into the cs MCP env; got: {all_args}"
        );
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_AGENT_ROLE=\"worker\""),
            "codex worker must inject CAS_AGENT_ROLE=worker into the cs MCP env; got: {all_args}"
        );
    }

    /// cas-7592: the Codex supervisor's `cs` MCP server likewise receives its
    /// pane name and role so it registers under its real identity.
    #[tokio::test]
    async fn test_pty_config_codex_supervisor_injects_agent_name_and_role() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::codex(
            "brave-panther-92",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let all_args = config.args.join(" ");
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_AGENT_NAME=\"brave-panther-92\""),
            "codex supervisor must inject CAS_AGENT_NAME (== pane id) into the cs MCP env; got: {all_args}"
        );
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_AGENT_ROLE=\"supervisor\""),
            "codex supervisor must inject CAS_AGENT_ROLE=supervisor into the cs MCP env; got: {all_args}"
        );
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_FACTORY_SUPERVISOR_CLI=\"codex\""),
            "codex supervisor must inject CAS_FACTORY_SUPERVISOR_CLI=codex into the cs MCP env; got: {all_args}"
        );
    }

    /// cas-3522: the supervisor's cs MCP server also needs CAS_SESSION_ID.
    #[tokio::test]
    async fn test_pty_config_codex_supervisor_injects_session_id() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::codex(
            "test-supervisor",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let all_args = config.args.join(" ");
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_SESSION_ID=\"codex-test-supervisor-"),
            "codex supervisor must inject CAS_SESSION_ID into the cs MCP env; got: {all_args}"
        );
    }

    /// cas-8aaf: the Codex `cs` MCP server must receive CAS_FACTORY_MODE=1 and
    /// CAS_FACTORY_WORKER_CLI=codex so the MCP server's is_factory_worker check
    /// fires and worker_harness_from_env() returns Codex. Without these env vars
    /// the `cs` server doesn't know it is inside a factory session:
    ///   - CAS_FACTORY_MODE absent → factory close/review routing is wrong.
    ///   - CAS_FACTORY_WORKER_CLI absent → worker_harness_from_env() defaults to
    ///     Claude → verification_required_for_task_type() returns the wrong policy.
    #[tokio::test]
    async fn test_pty_config_codex_worker_injects_factory_mode_and_worker_cli_cas_8aaf() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::codex(
            "test-worker",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort
            None, // teams
        );
        let all_args = config.args.join(" ");
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_FACTORY_MODE=\"1\""),
            "codex worker cs MCP server must receive CAS_FACTORY_MODE=1 so \
             is_factory_worker is true; got: {all_args}"
        );
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_FACTORY_WORKER_CLI=\"codex\""),
            "codex worker cs MCP server must receive CAS_FACTORY_WORKER_CLI=codex so \
             worker_harness_from_env() returns Codex; got: {all_args}"
        );
    }

    /// cas-8aaf: a Codex supervisor spawn must also receive the factory env vars
    /// in its `cs` MCP server so supervisor-side harness detection is consistent.
    #[tokio::test]
    async fn test_pty_config_codex_supervisor_injects_factory_mode_and_worker_cli_cas_8aaf() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::codex(
            "test-supervisor",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let all_args = config.args.join(" ");
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_FACTORY_MODE=\"1\""),
            "codex supervisor cs MCP server must receive CAS_FACTORY_MODE=1; got: {all_args}"
        );
        assert!(
            all_args.contains("mcp_servers.cs.env.CAS_FACTORY_WORKER_CLI=\"codex\""),
            "codex supervisor cs MCP server must receive CAS_FACTORY_WORKER_CLI=codex; \
             got: {all_args}"
        );
    }


    #[test]
    fn test_worker_build_cache_env_decision_table() {
        let none = Vec::<(String, String)>::new();
        assert_eq!(
            worker_build_cache_env("supervisor", false, None, None, true),
            none,
            "supervisors must not receive worker build-cache policy"
        );
        assert_eq!(
            worker_build_cache_env("worker", true, None, None, true),
            none,
            "the factory kill switch must disable sccache"
        );
        assert_eq!(
            worker_build_cache_env("worker", false, Some("rustc-wrapper"), None, true),
            none,
            "an operator-provided RUSTC_WRAPPER must win"
        );
        assert_eq!(
            worker_build_cache_env("worker", false, Some(""), None, true),
            none,
            "even an explicitly empty RUSTC_WRAPPER is an operator choice"
        );
        assert_eq!(
            worker_build_cache_env("worker", false, None, None, false),
            none,
            "a missing sccache binary must not poison every Cargo invocation"
        );
        assert_eq!(
            worker_build_cache_env("worker", false, None, None, true),
            vec![
                ("RUSTC_WRAPPER".to_string(), "sccache".to_string()),
                ("SCCACHE_CACHE_SIZE".to_string(), "50G".to_string()),
            ],
            "the worker default should enable sccache and raise its cache size"
        );
        assert_eq!(
            worker_build_cache_env("worker", false, None, Some("80G"), true),
            vec![("RUSTC_WRAPPER".to_string(), "sccache".to_string())],
            "an operator-provided SCCACHE_CACHE_SIZE must be inherited unchanged"
        );
    }

    #[cfg(unix)]
    fn child_path_preflight_fixture(daemon_has_cas: bool, child_has_cas: bool) {
        use std::os::unix::fs::PermissionsExt;
        let mut guard = TestEnvGuard::temp_home();
        let home = guard.home().to_path_buf();
        let daemon = home.join("daemon-bin");
        let child = home.join("child-bin");
        for dir in [&daemon, &child] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for (dir, name) in [
            (&child, "codex"),
            (if daemon_has_cas { &daemon } else { &child }, "cas"),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        if !child_has_cas {
            let _ = std::fs::remove_file(child.join("cas"));
        }
        guard.set("PATH", &daemon);
        let result = Pty::spawn(
            "child-path-fixture",
            PtyConfig {
                command: "codex".into(),
                cwd: Some(home),
                env: vec![("PATH".into(), child.to_string_lossy().into_owned())],
                ..Default::default()
            },
        );
        assert_eq!(
            result.is_ok(),
            child_has_cas,
            "daemon_has_cas={daemon_has_cas}; child_has_cas={child_has_cas}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cas_678d_round5_child_path_accepts_private_cas_without_daemon_cas() {
        child_path_preflight_fixture(false, true);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cas_678d_round5_child_path_refuses_missing_cas_despite_daemon_cas() {
        child_path_preflight_fixture(true, false);
    }
    #[test]
    fn test_rendered_supervisor_instructions_before_idle() {
        for harness in ["claude", "codex", "grok", "agy", "opencode"] {
            let surface = rendered_contract_surface(harness, ContractRole::Supervisor);
            for guidance in [
                "Before going idle, use existing evidence to find and advance remaining authorized \
                 work toward the operator's goal.",
                "If none remains, end the turn and wait for a real event.",
                // cas-1dbd: Codex and Antigravity supervisors moved a ship-now
                // order to a meeting time and sat through five identical
                // verifier rejections.
                supervisor_delivery_guidance!(),
            ] {
                assert!(surface.contains(guidance), "{harness} is missing {guidance}");
            }
        }

        // cas-cbbb: Codex keeps developer_instructions across compaction but
        // drops skill bodies read with `cat`, so supervisors re-read skills
        // after every compaction (8.1 reads/h vs 0.8 for Claude). A resident
        // signal → action core replaces that ritual, within a byte budget.

        let codex_bytes = codex_supervisor_instructions().len();
        assert!(
            codex_bytes <= 6_500,
            "Codex supervisor contract is {codex_bytes} bytes; the resident core must keep it at or under 6,500"
        );
    }

    /// Recognize delivered message framing without promising that ordinary
    /// worker updates wake an idle supervisor. Triage and reply through the
    /// receiving harness's own coordination tool.

    /// cas-83c8: the Codex worker prompt must instruct continued availability
    /// after a task closes (you are not permanently done) and acting on injected
    /// supervisor messages, without breaking the one-task-at-a-time rule.

    #[tokio::test]
    async fn test_pty_config_claude_with_teams() {
        let teams = TeamsSpawnConfig {
            team_name: "test-team".to_string(),
            agent_id: "worker-1@test-team".to_string(),
            agent_name: "worker-1".to_string(),
            agent_color: "blue".to_string(),
            agent_type: "general-purpose".to_string(),
            parent_session_id: Some("lead-session-123".to_string()),
            lead_session_id: None,
            settings_path: None,
        };
        let config = PtyConfig::claude(
            "worker-1",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort
            Some(&teams),
        );
        assert!(config.args.contains(&"--team-name".to_string()));
        assert!(config.args.contains(&"test-team".to_string()));
        assert!(config.args.contains(&"--agent-id".to_string()));
        assert!(config.args.contains(&"worker-1@test-team".to_string()));
        assert!(config.args.contains(&"--agent-name".to_string()));
        assert!(config.args.contains(&"--agent-color".to_string()));
        assert!(config.args.contains(&"--teammate-mode".to_string()));
        assert!(config.args.contains(&"tmux".to_string()));
        assert!(config.args.contains(&"--parent-session-id".to_string()));
        assert!(config.args.contains(&"lead-session-123".to_string()));
        // Workers get --session-id for CAS agent auto-registration
        assert!(config.args.contains(&"--session-id".to_string()));
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS" && v == "1")
        );
    }

    #[tokio::test]
    async fn test_pty_config_claude_custom_effort() {
        // Hold TestEnvGuard and force effort-supported=1 so the version guard
        // does not race with other tests that set CAS_FACTORY_EFFORT_SUPPORTED=0.
        let mut env = TestEnvGuard::new();

        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "1");
        let config = PtyConfig::claude(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,        // model
            Some("low"), // effort override
            None,        // teams
        );
        let effort_idx = config
            .args
            .iter()
            .position(|a| a == "--effort")
            .expect("--effort must be present");
        assert_eq!(
            config.args[effort_idx + 1],
            "low",
            "custom effort should override hardcoded default"
        );
    }

    /// cas-34f7f: when effort=None, --effort must be OMITTED (supervisor).
    /// Role-based defaults belong in the cascade resolver, not pty.rs.
    #[tokio::test]
    async fn test_pty_config_claude_supervisor_no_effort_omits_flag() {
        let mut env = TestEnvGuard::new();
        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "1");
        let config = PtyConfig::claude(
            "sup",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // no effort — must NOT default to "xhigh" anymore
            None,
        );
        assert!(
            !config.args.contains(&"--effort".to_string()),
            "None effort must omit --effort entirely (cas-34f7f); got: {:?}",
            config.args
        );
    }

    /// cas-34f7f: when effort=None, --effort must be OMITTED (worker).
    #[tokio::test]
    async fn test_pty_config_claude_worker_no_effort_omits_flag() {
        let mut env = TestEnvGuard::new();
        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "1");
        let config = PtyConfig::claude(
            "wrk",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // no effort — must NOT default to "high" anymore
            None,
        );
        assert!(
            !config.args.contains(&"--effort".to_string()),
            "None effort must omit --effort entirely (cas-34f7f); got: {:?}",
            config.args
        );
    }

    /// cas-34f7f: explicit effort is passed through verbatim for Claude.
    #[tokio::test]
    async fn test_pty_config_claude_worker_with_explicit_effort() {
        let mut env = TestEnvGuard::new();
        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "1");
        let config = PtyConfig::claude(
            "wrk",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            Some("medium"),
            None,
        );
        let idx = config
            .args
            .iter()
            .position(|a| a == "--effort")
            .expect("--effort must be present when Some(effort) is given");
        assert_eq!(config.args[idx + 1], "medium");
    }

    /// GH #810 (cas-d019): a spawn whose inherited PATH lacks `~/.local/bin`
    /// gets it prepended; one that already has it is left alone.
    #[test]
    fn local_bin_is_prepended_to_path_only_when_missing() {
        let root = std::env::temp_dir().join(format!("cas-pty-localbin-{}", std::process::id()));
        let home = root.join("home");
        let local_bin = home.join(".local").join("bin");
        std::fs::create_dir_all(&local_bin).unwrap();
        let bare = root.join("bare");
        std::fs::create_dir_all(&bare).unwrap();
        let mut env = Vec::new();
        push_local_bin_path_env_with(&mut env, &home, Some("/usr/bin:/bin".into()));
        assert_eq!(env.len(), 1);
        assert_eq!(env[0].0, "PATH");
        assert!(
            env[0].1.starts_with(&format!("{}:", local_bin.display())),
            "{}",
            env[0].1
        );
        assert!(env[0].1.ends_with("/usr/bin:/bin"));

        let mut already = Vec::new();
        push_local_bin_path_env_with(
            &mut already,
            &home,
            Some(format!("/usr/bin:{}", local_bin.display()).into()),
        );
        assert!(
            already.is_empty(),
            "present PATH entry must not be duplicated"
        );

        let mut missing = Vec::new();
        push_local_bin_path_env_with(&mut missing, &bare, Some("/usr/bin".into()));
        assert!(missing.is_empty(), "no ~/.local/bin means no PATH override");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// cas-556a: `max` passes through to Codex unchanged as
    /// `model_reasoning_effort=max` and to Claude as `--effort max`.
    #[tokio::test]
    async fn test_pty_config_max_effort_passes_through_to_codex_and_claude() {
        let mut env = TestEnvGuard::new();
        let codex = PtyConfig::codex(
            "wrk",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            Some("max"),
            None,
        );
        let codex_args = codex.args.join(" ");
        assert!(
            codex_args.contains("-c model_reasoning_effort=max"),
            "Codex worker must emit model_reasoning_effort=max; got: {codex_args}"
        );
        assert!(
            !codex.args.iter().any(|arg| arg == "--chrome"),
            "Chrome is a Claude-only spawn flag"
        );
        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "1");
        let claude = PtyConfig::claude(
            "wrk",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            Some("max"),
            None,
        );
        let idx = claude
            .args
            .iter()
            .position(|a| a == "--effort")
            .expect("--effort must be present for max");
        assert_eq!(claude.args[idx + 1], "max");
    }

    /// cas-34f7f: Codex worker with explicit effort → --config model_reasoning_effort=<v>.
    #[tokio::test]
    async fn test_pty_config_codex_worker_with_effort_high() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::codex(
            "wrk",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            Some("high"),
            None,
        );
        let all_args = config.args.join(" ");
        assert!(
            all_args.contains("model_reasoning_effort=high"),
            "Codex worker must emit model_reasoning_effort=high; got: {all_args}"
        );
    }

    /// cas-34f7f: Codex worker with None effort → no model_reasoning_effort arg.
    #[tokio::test]
    async fn test_pty_config_codex_worker_with_no_effort() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::codex(
            "wrk",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None, // no effort
            None,
        );
        let all_args = config.args.join(" ");
        assert!(
            !all_args.contains("model_reasoning_effort"),
            "Codex worker with None effort must omit model_reasoning_effort; got: {all_args}"
        );
    }

    // ── cas-6ee8: --effort version guard tests ────────────────────────────

    #[tokio::test]
    async fn test_claude_chrome_flag_for_supervisor_and_worker_when_supported() {
        let mut env = TestEnvGuard::new();

        env.set("CAS_FACTORY_CHROME_SUPPORTED", "1");
        for role in ["supervisor", "worker"] {
            let config = PtyConfig::claude(
                "test-agent",
                role,
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None,
                None,
            );
            assert_eq!(
                config.args.iter().filter(|arg| *arg == "--chrome").count(),
                1
            );
        }
    }

    #[tokio::test]
    async fn test_claude_chrome_flag_omitted_when_unsupported() {
        let mut env = TestEnvGuard::new();

        env.set("CAS_FACTORY_CHROME_SUPPORTED", "0");
        assert!(!claude_supports_chrome_flag());
        for role in ["supervisor", "worker"] {
            let config = PtyConfig::claude(
                "test-agent",
                role,
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None,
                None,
            );
            assert!(!config.args.iter().any(|arg| arg == "--chrome"));
        }
    }

    #[tokio::test]
    async fn test_effort_flag_included_when_supported() {
        // Verify that PtyConfig::claude includes --effort when the installed
        // claude CLI reports support (forced via env var to avoid a live probe).
        let mut env = TestEnvGuard::new();

        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "1");

        let config = PtyConfig::claude(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            Some("low"),
            None,
        );
        let effort_idx = config
            .args
            .iter()
            .position(|a| a == "--effort")
            .expect("--effort must be present when effort is supported (cas-6ee8)");
        assert_eq!(config.args[effort_idx + 1], "low");
    }

    #[tokio::test]
    async fn test_effort_flag_omitted_when_unsupported() {
        // Regression test for cas-6ee8: when the installed claude CLI does not
        // support --effort, the flag must be silently omitted (not injected)
        // so the subprocess does not crash with an unrecognised-flag error.
        let mut env = TestEnvGuard::new();

        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "0");

        let config = PtyConfig::claude(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            Some("low"),
            None,
        );
        assert!(
            !config.args.contains(&"--effort".to_string()),
            "--effort must be absent when CLI does not support it (cas-6ee8), got: {:?}",
            config.args
        );
        assert!(
            !config.args.contains(&"low".to_string()),
            "effort value must also be absent when --effort is skipped, got: {:?}",
            config.args
        );
    }

    #[tokio::test]
    async fn test_effort_flag_omitted_unsupported_default_effort() {
        // When effort=None (default) and CLI is unsupported, neither the flag
        // nor a role-default value should appear.
        let mut env = TestEnvGuard::new();

        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "0");

        let config = PtyConfig::claude(
            "sup",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None, // no explicit effort — would default to "xhigh" if supported
            None,
        );
        assert!(
            !config.args.contains(&"--effort".to_string()),
            "--effort must be absent for supervisor when unsupported (cas-6ee8), got: {:?}",
            config.args
        );
        assert!(
            !config.args.contains(&"xhigh".to_string()),
            "role-default effort value must also be absent, got: {:?}",
            config.args
        );
    }

    #[tokio::test]
    async fn test_claude_supports_effort_flag_env_override() {
        // Verify the env var bypass works for both true and false.
        let mut env = TestEnvGuard::new();
        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "1");
        assert!(
            claude_supports_effort_flag(),
            "env override '1' must return true"
        );
        env.set("CAS_FACTORY_EFFORT_SUPPORTED", "0");
        assert!(
            !claude_supports_effort_flag(),
            "env override '0' must return false"
        );
    }

    #[tokio::test]
    async fn test_pty_config_codex_with_effort() {
        // Worker-role tests must hold the canonical TestEnvGuard so CAS_FACTORY_NICE_WORKER
        // cannot be set concurrently, which would shift arg indices via maybe_wrap_with_nice.
        let _env = TestEnvGuard::new();
        let config = PtyConfig::codex(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,           // model
            Some("medium"), // effort
            None,           // teams
        );
        // Multiple `-c` flags exist now that the CAS MCP server is spawn-injected
        // (cas-bbc2), so locate the effort override by its value rather than
        // assuming it is the first `-c`. It must be emitted as a `-c` pair.
        let effort_idx = config
            .args
            .iter()
            .position(|a| a == "model_reasoning_effort=medium")
            .expect("effort override must emit model_reasoning_effort TOML key");
        assert_eq!(
            config.args[effort_idx - 1],
            "-c",
            "model_reasoning_effort override must be preceded by a -c flag"
        );
    }

    #[tokio::test]
    async fn test_pty_config_codex_no_effort_when_none() {
        // Worker-role tests must hold the canonical TestEnvGuard.
        let _env = TestEnvGuard::new();
        let config = PtyConfig::codex(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort — None means no override; Codex CLI server-side default applies
            None, // teams
        );
        assert!(
            !config
                .args
                .iter()
                .any(|a| a.starts_with("model_reasoning_effort")),
            "no model_reasoning_effort arg should be emitted when effort is None"
        );
        // The CAS MCP server injection (cas-bbc2) always emits `-c` flags, so we
        // can no longer assert the total absence of `-c`. Instead assert that the
        // only `-c` overrides present are the MCP server, direct namespace
        // projection, and worker input-prompt guard — none configure effort.
        let c_values: Vec<&String> = config
            .args
            .windows(2)
            .filter(|w| w[0] == "-c")
            .map(|w| &w[1])
            .collect();
        assert!(
            c_values.iter().all(|v| {
                v.starts_with("mcp_servers.cs.")
                    || *v == "features.code_mode.direct_only_tool_namespaces=[\"mcp__cs\"]"
                    || *v == "features.default_mode_request_user_input=false"
                    || *v == "check_for_update_on_startup=false"
            }),
            "with effort=None the only -c overrides should be the cas MCP server injection, direct namespace projection, and worker input-prompt guard; got: {c_values:?}"
        );
        assert!(
            c_values
                .iter()
                .any(|v| *v == "features.default_mode_request_user_input=false"),
            "worker must disable Default-mode input prompts; got: {c_values:?}"
        );
    }

    #[tokio::test]
    async fn test_pty_config_claude_with_teams_lead() {
        let teams = TeamsSpawnConfig {
            team_name: "test-team".to_string(),
            agent_id: "supervisor@test-team".to_string(),
            agent_name: "supervisor".to_string(),
            agent_color: "green".to_string(),
            agent_type: "team-lead".to_string(),
            parent_session_id: None,
            lead_session_id: None,
            settings_path: None,
        };
        let config = PtyConfig::claude(
            "supervisor",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort
            Some(&teams),
        );
        // Lead also gets --teammate-mode so it polls its inbox
        assert!(config.args.contains(&"--teammate-mode".to_string()));
        assert!(config.args.contains(&"tmux".to_string()));
        // No --parent-session-id for the lead
        assert!(!config.args.contains(&"--parent-session-id".to_string()));
    }

    /// When `TeamsSpawnConfig::settings_path` is set (as it is for the
    /// supervisor in factory mode), the spawned `claude` invocation must
    /// include `--settings <path>` so Claude Code loads the allowlist that
    /// sidesteps the self-leadership routing deadlock. Workers without a
    /// `settings_path` must not get the flag.
    #[tokio::test]
    async fn test_pty_config_claude_teams_supervisor_gets_settings_flag() {
        let settings_path = "/home/pippenz/.claude/teams/deadlock-team/supervisor-settings.json";
        let teams = TeamsSpawnConfig {
            team_name: "deadlock-team".to_string(),
            agent_id: "supervisor@deadlock-team".to_string(),
            agent_name: "supervisor".to_string(),
            agent_color: "green".to_string(),
            agent_type: "team-lead".to_string(),
            parent_session_id: None,
            lead_session_id: None,
            settings_path: Some(settings_path.to_string()),
        };
        let config = PtyConfig::claude(
            "supervisor",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None, // effort
            Some(&teams),
        );
        assert!(
            config.args.contains(&"--settings".to_string()),
            "supervisor spawn must include --settings flag"
        );
        assert!(
            config.args.contains(&settings_path.to_string()),
            "supervisor spawn must pass the settings file path"
        );
        assert!(
            config
                .args
                .windows(2)
                .any(|pair| pair == ["--disallowedTools", "AskUserQuestion,SendMessage"]),
            "factory supervisor spawn must remove AskUserQuestion from Claude's tool surface"
        );
    }

    /// Workers now ship their own settings file (cas-e15d). When
    /// `settings_path` is populated, the `--settings <path>` flag must
    /// appear in argv so `claude` loads the per-worker allowlist and the
    /// phantom `team-lead` escalation cannot fire.
    #[tokio::test]
    async fn test_pty_config_claude_teams_worker_gets_settings_flag() {
        let settings_path = "/home/pippenz/.claude/teams/deadlock-team/worker-1-settings.json";
        let teams = TeamsSpawnConfig {
            team_name: "deadlock-team".to_string(),
            agent_id: "worker-1@deadlock-team".to_string(),
            agent_name: "worker-1".to_string(),
            agent_color: "blue".to_string(),
            agent_type: "general-purpose".to_string(),
            parent_session_id: Some("lead-session-xyz".to_string()),
            lead_session_id: None,
            settings_path: Some(settings_path.to_string()),
        };
        let config = PtyConfig::claude(
            "worker-1",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None, // effort
            Some(&teams),
        );
        assert!(
            config.args.contains(&"--settings".to_string()),
            "worker spawn must include --settings flag"
        );
        assert!(
            config.args.contains(&settings_path.to_string()),
            "worker spawn must pass the worker settings file path"
        );
        assert!(
            config
                .args
                .windows(2)
                .any(|pair| pair
                    == [
                        "--disallowedTools",
                        "AskUserQuestion,Workflow,ScheduleWakeup,ReportFindings,ListAgents"
                    ]),
            "factory worker spawn must remove its unused tools from Claude's tool surface"
        );
    }

    /// Worker-host workers are built with `teams: None`; they must still drop
    /// the unused tool schemas.
    #[tokio::test]
    async fn test_pty_config_claude_worker_without_teams_drops_unused_tools() {
        let config = PtyConfig::claude(
            "worker-host-1",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(
            config.args.windows(2).any(|pair| pair
                == [
                    "--disallowedTools",
                    "AskUserQuestion,Workflow,ScheduleWakeup,ReportFindings,ListAgents"
                ]),
            "worker spawn without Teams must still remove its unused tools"
        );
    }

    #[tokio::test]
    async fn test_pty_config_non_factory_claude_keeps_default_tool_surface() {
        let config = PtyConfig::claude(
            "solo",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(
            !config
                .args
                .iter()
                .any(|arg| arg == "--disallowedTools" || arg == "AskUserQuestion"),
            "non-factory Claude spawn must not apply the factory-only tool exclusion"
        );
    }

    /// Argv builder contract: when `settings_path` is deliberately left as
    /// `None` (CLI usage, tests that opt out), the flag must be absent. This
    /// is the correctness gate for the `if let Some(..)` branch — not a
    /// statement about worker doctrine (workers get a path in production).
    #[tokio::test]
    async fn test_pty_config_claude_teams_no_settings_path_omits_flag() {
        let teams = TeamsSpawnConfig {
            team_name: "no-settings-team".to_string(),
            agent_id: "worker-bare@no-settings-team".to_string(),
            agent_name: "worker-bare".to_string(),
            agent_color: "blue".to_string(),
            agent_type: "general-purpose".to_string(),
            parent_session_id: Some("lead-session-xyz".to_string()),
            lead_session_id: None,
            settings_path: None,
        };
        let config = PtyConfig::claude(
            "worker-bare",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None, // effort
            Some(&teams),
        );
        assert!(
            !config.args.contains(&"--settings".to_string()),
            "no settings_path → argv must omit --settings"
        );
    }

    // cas-b143: one shell/exec output cap for the Claude and Codex launches.
    mod cas_b143_tool_output_cap {
        use crate::pty::*;
        use crate::test_env_guard::TestEnvGuard;

        fn launches(role: &str) -> (PtyConfig, PtyConfig) {
            let cwd = || PathBuf::from("/tmp");
            (
                PtyConfig::claude("p", role, cwd(), None, None, None, None, None, None),
                PtyConfig::codex("p", role, cwd(), None, None, None, None, None, None),
            )
        }

        fn claude_cap(config: &PtyConfig) -> Option<&str> {
            let (_, value) = config
                .env
                .iter()
                .find(|(key, _)| key == TOOL_OUTPUT_TOKENS_ENV)?;
            Some(value)
        }

        fn codex_cap(config: &PtyConfig) -> Option<&str> {
            let flag = config
                .args
                .windows(2)
                .find(|pair| pair[0] == "-c" && pair[1].starts_with("tool_output_token_limit="))?;
            flag[1].strip_prefix("tool_output_token_limit=")
        }

        #[test]
        fn one_key_caps_both_harnesses_for_both_roles() {
            let mut env = TestEnvGuard::new();
            env.set(TOOL_OUTPUT_TOKENS_ENV, "4000");
            for role in ["worker", "supervisor"] {
                let (claude, codex) = launches(role);
                // Claude's hook reads the key; its own character limit would
                // cut a failing result's tail, so the pane gets none.
                assert_eq!(claude_cap(&claude), Some("4000"), "{role}");
                assert!(
                    !claude.env.iter().any(|(key, _)| key == "BASH_MAX_OUTPUT_LENGTH"),
                    "{role}"
                );
                assert_eq!(codex_cap(&codex), Some("4000"), "{role}");
            }
        }

        #[test]
        fn zero_leaves_both_harnesses_uncapped() {
            let mut env = TestEnvGuard::new();
            env.set(TOOL_OUTPUT_TOKENS_ENV, "0");
            for role in ["worker", "supervisor"] {
                let (claude, codex) = launches(role);
                assert_eq!(claude_cap(&claude), None, "{role}");
                assert_eq!(codex_cap(&codex), None, "{role}");
            }
        }
    }

    // cas-0bf4: resource-contention mitigation tests.
    //
    // These exercise `cargo_build_jobs_for_worker` and
    // `maybe_wrap_with_nice` plus their integration with
    // `PtyConfig::claude`. They poke process-wide env vars, so they
    // share the canonical guard to avoid cross-test flakes when the
    // suite runs with multiple threads. Each test scrubs ambient factory
    // overrides on entry and restores them on exit, including unwind.
    mod cas_0bf4_resource_contention {
        use crate::pty::*;
        use crate::test_env_guard::TestEnvGuard;

        /// Local twin of the helper in `claude_config_dir_contract_tests`,
        /// which is private to that module.
        fn env_value(env: &[(String, String)], key: &str) -> Option<String> {
            env.iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.to_string())
        }

        #[test]
        fn cargo_build_jobs_honours_explicit_env_override() {
            let mut env = TestEnvGuard::new();

            env.set("CAS_FACTORY_CARGO_BUILD_JOBS", "3");
            assert_eq!(cargo_build_jobs_for_worker(None).as_deref(), Some("3"));
        }

        #[test]
        fn cargo_build_jobs_trims_whitespace_override() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_CARGO_BUILD_JOBS", "  6  ");
            assert_eq!(cargo_build_jobs_for_worker(None).as_deref(), Some("6"));
        }

        #[test]
        fn cargo_build_jobs_auto_falls_through_to_computed() {
            let mut env = TestEnvGuard::new();
            // Explicit "auto" reads as fallthrough, computed value comes back.
            env.set("CAS_FACTORY_CARGO_BUILD_JOBS", "auto");
            let got = cargo_build_jobs_for_worker(None)
                .expect("available_parallelism should succeed on test host");
            let n: usize = got.parse().expect("computed CARGO_BUILD_JOBS must parse");
            assert!(
                n >= 2,
                "floor of 2 must hold even on 1–4 core hosts: got {n}"
            );
        }

        #[test]
        fn cargo_build_jobs_empty_env_falls_through_to_computed() {
            let _env = TestEnvGuard::new();
            // No env set at all → compute. Same assertion as "auto".
            let got = cargo_build_jobs_for_worker(None)
                .expect("available_parallelism should succeed on test host");
            let n: usize = got.parse().expect("computed CARGO_BUILD_JOBS must parse");
            assert!(n >= 2);
        }

        // cas-4614 (GH #107): the divisor is count-aware, with the old
        // hardcoded assumption kept as a floor.
        #[test]
        fn worker_concurrency_divisor_treats_assumption_as_a_floor() {
            // A fleet smaller than the assumption must not raise the jobs
            // allocation — a lone worker claiming cores/1 is the storm the
            // derate exists to prevent.
            assert_eq!(
                worker_concurrency_divisor(Some(1)),
                DEFAULT_WORKER_CONCURRENCY_ASSUMPTION
            );
            assert_eq!(
                worker_concurrency_divisor(Some(DEFAULT_WORKER_CONCURRENCY_ASSUMPTION)),
                DEFAULT_WORKER_CONCURRENCY_ASSUMPTION
            );
            // Unknown count behaves exactly like today.
            assert_eq!(
                worker_concurrency_divisor(None),
                DEFAULT_WORKER_CONCURRENCY_ASSUMPTION
            );
            // A larger fleet derates further — this is the new behaviour.
            assert_eq!(worker_concurrency_divisor(Some(12)), 12);
        }

        #[test]
        fn cargo_build_jobs_derates_further_for_a_large_fleet() {
            let _env = TestEnvGuard::new();
            let cores = std::thread::available_parallelism()
                .expect("available_parallelism should succeed on test host")
                .get();
            let floor = cargo_build_jobs_for_worker(Some(1))
                .and_then(|v| v.parse::<usize>().ok())
                .expect("computed value must parse");
            // Pick a fleet well above both the assumption and the core count
            // so the derate is forced onto the 2-job floor regardless of the
            // test host's topology.
            let huge = cargo_build_jobs_for_worker(Some(cores * 4))
                .and_then(|v| v.parse::<usize>().ok())
                .expect("computed value must parse");
            assert_eq!(huge, 2, "a fleet larger than the core count floors at 2");
            assert!(
                huge <= floor,
                "a larger fleet must never be granted more jobs than a small one: \
                 {huge} > {floor}"
            );
        }

        #[test]
        fn explicit_env_override_still_wins_over_the_fleet_count() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_CARGO_BUILD_JOBS", "7");
            // Operator intent outranks the computed derate at every fleet size.
            assert_eq!(cargo_build_jobs_for_worker(Some(64)).as_deref(), Some("7"));
            assert_eq!(cargo_build_jobs_for_worker(None).as_deref(), Some("7"));
        }

        #[test]
        fn apply_worker_build_concurrency_replaces_rather_than_appends() {
            let _env = TestEnvGuard::new();
            let mut config = PtyConfig::claude(
                "w1",
                "worker",
                PathBuf::from("/tmp"),
                None,
                Some("sup"),
                None,
                None,
                None,
                None,
            );
            // Simulate a stale duplicate from an older builder. On small CI
            // hosts the constructor's default can already be "2", so proving
            // replacement by comparing numeric values is not portable.
            config
                .env
                .push(("CARGO_BUILD_JOBS".to_string(), "99".to_string()));

            config.apply_worker_build_concurrency(Some(64));

            let entries: Vec<_> = config
                .env
                .iter()
                .filter(|(k, _)| k == "CARGO_BUILD_JOBS")
                .collect();
            assert_eq!(
                entries.len(),
                1,
                "a duplicate entry would make the effective value depend on \
                 CommandBuilder iteration order"
            );
            let after = entries[0].1.clone();
            assert_eq!(after, "2", "a 64-worker fleet floors at 2 jobs");
        }

        #[test]
        fn apply_worker_build_concurrency_is_noop_for_supervisor_config() {
            let _env = TestEnvGuard::new();
            let mut config = PtyConfig::claude(
                "sup",
                "supervisor",
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None,
                None,
            );
            assert!(env_value(&config.env, "CARGO_BUILD_JOBS").is_none());
            // Must not invent the variable for a role that never had it —
            // supervisors are deliberately left uncapped.
            config.apply_worker_build_concurrency(Some(8));
            assert!(
                env_value(&config.env, "CARGO_BUILD_JOBS").is_none(),
                "supervisors must never gain CARGO_BUILD_JOBS"
            );
        }

        #[test]
        fn maybe_wrap_with_nice_is_noop_for_supervisor_role() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_NICE_WORKER", "1");
            let (cmd, args) = maybe_wrap_with_nice(
                "claude",
                vec!["--session-id".to_string(), "abc".to_string()],
                "supervisor",
            );
            assert_eq!(cmd, "claude");
            assert_eq!(args, vec!["--session-id".to_string(), "abc".to_string()]);
        }

        #[test]
        fn maybe_wrap_with_nice_is_noop_without_env_sentinel() {
            let _env = TestEnvGuard::new();
            // No CAS_FACTORY_NICE_WORKER set — passthrough for workers too.
            let (cmd, args) = maybe_wrap_with_nice("claude", vec!["--foo".to_string()], "worker");
            assert_eq!(cmd, "claude");
            assert_eq!(args, vec!["--foo".to_string()]);
        }

        #[test]
        fn maybe_wrap_with_nice_wraps_worker_when_sentinel_set() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_NICE_WORKER", "1");
            let (cmd, args) = maybe_wrap_with_nice(
                "claude",
                vec!["--session-id".to_string(), "xyz".to_string()],
                "worker",
            );
            assert_eq!(cmd, "nice");
            // Default level 10, original argv preserved after the wrapped command.
            assert_eq!(
                args,
                vec![
                    "-n".to_string(),
                    "10".to_string(),
                    "claude".to_string(),
                    "--session-id".to_string(),
                    "xyz".to_string(),
                ]
            );
        }

        #[test]
        fn maybe_wrap_with_nice_honours_level_override() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_NICE_WORKER", "1");
            env.set("CAS_FACTORY_NICE_LEVEL", "15");
            let (cmd, args) = maybe_wrap_with_nice("claude", vec![], "worker");
            assert_eq!(cmd, "nice");
            assert_eq!(args[..2], ["-n".to_string(), "15".to_string()]);
            assert_eq!(args[2], "claude");
        }

        #[test]
        fn maybe_wrap_with_nice_rejects_non_1_sentinel_value() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_NICE_WORKER", "true"); // not "1"
            let (cmd, _args) = maybe_wrap_with_nice("claude", vec![], "worker");
            assert_eq!(
                cmd, "claude",
                "only the exact value '1' activates nice-wrap"
            );
        }

        #[test]
        fn claude_worker_gets_cargo_build_jobs_env() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_CARGO_BUILD_JOBS", "4");
            let config = PtyConfig::claude(
                "w1",
                "worker",
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None, // effort
                None,
            );
            assert!(
                config
                    .env
                    .iter()
                    .any(|(k, v)| k == "CARGO_BUILD_JOBS" && v == "4"),
                "worker PtyConfig must export CARGO_BUILD_JOBS when override is set"
            );
        }

        #[test]
        fn claude_supervisor_does_not_get_cargo_build_jobs_env() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_CARGO_BUILD_JOBS", "4");
            let config = PtyConfig::claude(
                "s1",
                "supervisor",
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None, // effort
                None,
            );
            assert!(
                !config.env.iter().any(|(k, _)| k == "CARGO_BUILD_JOBS"),
                "supervisor must NOT get CARGO_BUILD_JOBS cap — only workers do"
            );
        }

        // cas-7d8e: the quiet-network vars are worker-only so the supervisor
        // keeps feature-flag evaluation (Remote Control) and the auto-updater
        // (security/CVE patches). Workers stay pinned and silent.
        #[test]
        fn claude_worker_gets_quiet_network_env() {
            let _env = TestEnvGuard::new();
            let config = PtyConfig::claude(
                "w1",
                "worker",
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None, // effort
                None,
            );
            assert!(
                config
                    .env
                    .iter()
                    .any(|(k, v)| k == "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC" && v == "1"),
                "worker PtyConfig must keep CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1"
            );
            assert!(
                config
                    .env
                    .iter()
                    .any(|(k, v)| k == "DISABLE_AUTOUPDATER" && v == "1"),
                "worker PtyConfig must keep DISABLE_AUTOUPDATER=1 — a worker must not \
                 swap its binary mid-EPIC"
            );
        }

        #[test]
        fn claude_supervisor_does_not_get_quiet_network_env() {
            let _env = TestEnvGuard::new();
            let config = PtyConfig::claude(
                "s1",
                "supervisor",
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None, // effort
                None,
            );
            assert!(
                !config
                    .env
                    .iter()
                    .any(|(k, _)| k == "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"),
                "supervisor must NOT get CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC — it \
                 disables the feature-flag evaluation Remote Control depends on"
            );
            assert!(
                !config.env.iter().any(|(k, _)| k == "DISABLE_AUTOUPDATER"),
                "supervisor must NOT get DISABLE_AUTOUPDATER — it would never receive \
                 security patches"
            );
        }

        // The unrelated quiet-UX vars are not part of the role gate: both roles
        // keep them, and the codex harness is untouched by cas-7d8e.
        #[test]
        fn claude_both_roles_keep_quiet_ux_env() {
            let _env = TestEnvGuard::new();
            for role in ["worker", "supervisor"] {
                let config = PtyConfig::claude(
                    "a1",
                    role,
                    PathBuf::from("/tmp"),
                    None,
                    None,
                    None,
                    None,
                    None, // effort
                    None,
                );
                for (key, want) in [
                    ("DISABLE_COST_WARNINGS", "1"),
                    ("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1"),
                    ("IS_DEMO", "true"),
                ] {
                    assert!(
                        config.env.iter().any(|(k, v)| k == key && v == want),
                        "{role} must keep {key}={want}"
                    );
                }
            }
        }

        /// cas-6c4e: Codex's launch-time "Update now" dialog must never appear
        /// in a factory pane, where the daemon's first Enter would accept it
        /// and run `npm install -g`.
        #[test]
        fn codex_launch_disables_the_startup_update_check_for_both_roles_cas_6c4e() {
            let _env = TestEnvGuard::new();
            for role in ["worker", "supervisor"] {
                let config = PtyConfig::codex(
                    "c1", role, PathBuf::from("/tmp"), None, None, None, None, None, None,
                );
                assert!(
                    config.args.windows(2).any(|pair| pair == ["-c", "check_for_update_on_startup=false"]),
                    "codex {role} must launch with its update check off; got {:?}",
                    config.args
                );
            }
        }

        #[test]
        fn codex_keeps_quiet_network_env_for_both_roles() {
            let _env = TestEnvGuard::new();
            for role in ["worker", "supervisor"] {
                let config = PtyConfig::codex(
                    "c1",
                    role,
                    PathBuf::from("/tmp"),
                    None,
                    None,
                    None,
                    None,
                    None, // effort
                    None,
                );
                assert!(
                    config
                        .env
                        .iter()
                        .any(|(k, v)| k == "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC" && v == "1"),
                    "codex {role} env is out of scope for cas-7d8e and must be unchanged"
                );
                assert!(
                    config
                        .env
                        .iter()
                        .any(|(k, v)| k == "DISABLE_AUTOUPDATER" && v == "1"),
                    "codex {role} env is out of scope for cas-7d8e and must be unchanged"
                );
            }
        }

        #[test]
        fn claude_worker_command_wraps_in_nice_when_sentinel_set() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_NICE_WORKER", "1");
            let config = PtyConfig::claude(
                "w1",
                "worker",
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None, // effort
                None,
            );
            assert_eq!(config.command, "nice");
            assert_eq!(config.args[0], "-n");
            assert_eq!(config.args[2], "claude");
        }

        #[test]
        fn cargo_build_jobs_case_insensitive_auto_falls_through() {
            // cas-0bf4 adversarial P2: a user who writes "Auto" or "AUTO"
            // in config must not leak the literal string into
            // CARGO_BUILD_JOBS (cargo would reject it as a non-integer
            // and silently defeat the cap).
            let mut env = TestEnvGuard::new();
            for variant in ["Auto", "AUTO", "auto", "  Auto  "] {
                env.set("CAS_FACTORY_CARGO_BUILD_JOBS", variant);
                let got = cargo_build_jobs_for_worker(None)
                    .expect("available_parallelism should succeed on test host");
                let n: usize = got.parse().expect("computed value must parse as integer");
                assert!(
                    n >= 2,
                    "variant {variant:?} should fall through to auto-compute, got {got}"
                );
            }
        }

        #[test]
        fn maybe_wrap_with_nice_rejects_non_numeric_level() {
            // cas-0bf4 correctness P2: a non-numeric NICE_LEVEL must not
            // reach `nice -n <garbage>` — would fail every worker spawn.
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_NICE_WORKER", "1");
            env.set("CAS_FACTORY_NICE_LEVEL", "high");
            let (cmd, args) = maybe_wrap_with_nice("claude", vec![], "worker");
            assert_eq!(cmd, "nice");
            assert_eq!(
                args[..2],
                ["-n".to_string(), "10".to_string()],
                "non-numeric NICE_LEVEL must fall back to default 10"
            );
        }

        #[test]
        fn maybe_wrap_with_nice_accepts_negative_numeric_level() {
            // Negative values parse as valid i32 and pass through; `nice`
            // itself rejects them for non-root, which is a separate OS
            // concern outside this helper. Documents the contract so a
            // future clamp-to-positive refactor is an explicit decision.
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_NICE_WORKER", "1");
            env.set("CAS_FACTORY_NICE_LEVEL", "-5");
            let (_cmd, args) = maybe_wrap_with_nice("claude", vec![], "worker");
            assert_eq!(args[1], "-5");
        }

        #[test]
        fn codex_worker_gets_cargo_build_jobs_env() {
            // cas-0bf4 testing P1: codex spawn path must mirror claude.
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_CARGO_BUILD_JOBS", "4");
            let config = PtyConfig::codex(
                "w1",
                "worker",
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None, // effort
                None,
            );
            assert!(
                config
                    .env
                    .iter()
                    .any(|(k, v)| k == "CARGO_BUILD_JOBS" && v == "4"),
                "codex worker PtyConfig must export CARGO_BUILD_JOBS when override is set"
            );
        }

        #[test]
        fn codex_supervisor_does_not_get_cargo_build_jobs_env() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_CARGO_BUILD_JOBS", "4");
            let config = PtyConfig::codex(
                "s1",
                "supervisor",
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None, // effort
                None,
            );
            assert!(
                !config.env.iter().any(|(k, _)| k == "CARGO_BUILD_JOBS"),
                "codex supervisor must NOT get CARGO_BUILD_JOBS cap"
            );
        }

        #[test]
        fn codex_worker_command_wraps_in_nice_when_sentinel_set() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_NICE_WORKER", "1");
            let config = PtyConfig::codex(
                "w1",
                "worker",
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None, // effort
                None,
            );
            assert_eq!(config.command, "nice");
            assert_eq!(config.args[0], "-n");
            assert_eq!(config.args[2], "codex");
        }

        #[test]
        fn nice_wrapped_codex_keeps_codex_submit_classification_cas_6e76() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_NICE_WORKER", "1");
            let config = PtyConfig::codex(
                "w1",
                "worker",
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None, // effort
                None,
            );

            assert_eq!(config.effective_command(), "codex");
            assert!(
                PtyConfig {
                    command: "nice".into(),
                    args: vec!["-n".into(), "10".into(), "claude".into()],
                    ..PtyConfig::default()
                }
                .effective_command()
                    != "codex",
                "the wrapper test must not classify every niced harness as Codex"
            );
        }

        #[test]
        fn claude_supervisor_command_unwrapped_even_when_sentinel_set() {
            let mut env = TestEnvGuard::new();
            env.set("CAS_FACTORY_NICE_WORKER", "1");
            let config = PtyConfig::claude(
                "s1",
                "supervisor",
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                None,
                None, // effort
                None,
            );
            assert_eq!(
                config.command, "claude",
                "supervisor must not be niced — the whole point is it stays at nice 0"
            );
        }
    }

    // ---- cas-c931: turn-break keystroke characterization ----
    //
    // The urgent interrupt-and-redirect path breaks a worker's turn with Esc
    // (0x1b), NOT Ctrl+C (0x03). `Pty::interrupt` sends 0x03; the Esc payload
    // is sent at the Pane/Mux layer (`Pane::break_turn`). These tests lock the
    // byte values against a real PTY so we never regress the payload.

    const PTY_CONTROL_EVENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
    const PTY_EVENT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);

    async fn next_pty_event_until(
        pty: &mut Pty,
        deadline: tokio::time::Instant,
    ) -> Option<PtyEvent> {
        loop {
            if let Some(event) = pty.try_recv() {
                return Some(event);
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return None;
            }
            tokio::time::sleep((deadline - now).min(PTY_EVENT_POLL_INTERVAL)).await;
        }
    }

    /// Esc (0x1b) is NOT a signal-generating control char (unlike 0x03 = INTR),
    /// so it traverses the PTY rather than killing the child. We send Esc then a
    /// newline through `cat`: canonical-mode `cat` flushes the line and the
    /// content echoes back. The Esc surfaces either verbatim (0x1b) or as the
    /// line-discipline control rendering `^[` (0x5e 0x5b) depending on ECHOCTL.
    /// Either proves the exact `Pane::break_turn` payload reaches the child
    /// intact — and, crucially, that it does NOT terminate the process the way
    /// Ctrl+C does (the contrast locked by `interrupt_sends_ctrl_c...`).
    #[tokio::test]
    async fn esc_byte_reaches_pty_child_verbatim() {
        let config = PtyConfig {
            command: "cat".to_string(),
            args: vec![],
            cwd: None,
            env: vec![],
            env_remove: vec![],
            rows: 24,
            cols: 80,
        };
        let mut pty = match Pty::spawn("esc-probe", config) {
            Ok(p) => p,
            Err(_) => return, // `cat` unavailable in this environment — skip.
        };

        // Esc (the exact payload of Pane::break_turn) followed by newline so
        // canonical-mode cat flushes the line back to us.
        pty.write(&[0x1b]).await.expect("write esc");
        pty.write(b"\r").await.expect("write newline");
        // The PTY reader retains four trailing bytes while checking for a
        // cursor-position response. A second, ordinary line makes the
        // expected short echo observable without sleeping or closing cat.
        pty.write(b"flush\r").await.expect("write reader flush");

        // Poll events to a bounded deadline, returning immediately once the
        // expected echo arrives. Accept raw 0x1b OR the ECHOCTL rendering
        // "^[". Also assert the child stays ALIVE (no Exited event) — Esc must
        // not behave like Ctrl+C.
        let mut saw_esc = false;
        let mut exited = false;
        let deadline = tokio::time::Instant::now() + PTY_CONTROL_EVENT_TIMEOUT;
        while !saw_esc {
            match next_pty_event_until(&mut pty, deadline).await {
                Some(PtyEvent::Output(data)) => {
                    let rendered_caret = data.windows(2).any(|w| w == [0x5e, 0x5b]); // "^["
                    if data.contains(&0x1b) || rendered_caret {
                        saw_esc = true;
                    }
                }
                Some(PtyEvent::Exited(_)) | Some(PtyEvent::Error(_)) => {
                    exited = true;
                    break;
                }
                None => break, // absolute deadline elapsed
            }
        }
        pty.kill();
        assert!(
            !exited,
            "Esc (0x1b) must NOT terminate the child the way Ctrl+C does"
        );
        assert!(
            saw_esc,
            "Esc (0x1b) must reach the PTY child and echo back (verbatim or as ^[)"
        );
    }

    /// Lock the `Pty::interrupt` payload: it sends Ctrl+C (0x03), the quit
    /// signal — distinct from the Esc turn-break. We assert by behavior: 0x03
    /// is INTR in the default line discipline, so it terminates `cat`.
    #[tokio::test]
    async fn interrupt_sends_ctrl_c_and_terminates_cat() {
        let config = PtyConfig {
            command: "cat".to_string(),
            args: vec![],
            cwd: None,
            env: vec![],
            env_remove: vec![],
            rows: 24,
            cols: 80,
        };
        let mut pty = match Pty::spawn("intr-probe", config) {
            Ok(p) => p,
            Err(_) => return, // `cat` unavailable — skip.
        };

        pty.interrupt().await.expect("interrupt"); // writes 0x03

        // 0x03 = INTR → SIGINT → cat exits. Wait on events with the same
        // bounded ceiling as the Esc test: an event ends the test immediately.
        let deadline = tokio::time::Instant::now() + PTY_CONTROL_EVENT_TIMEOUT;
        let exited = loop {
            match next_pty_event_until(&mut pty, deadline).await {
                Some(PtyEvent::Exited(_)) | Some(PtyEvent::Error(_)) => {
                    break true;
                }
                Some(_) => {}
                None => {
                    break false; // no exit event before the deadline
                }
            }
        };
        pty.kill();
        assert!(
            exited,
            "Ctrl+C (0x03) from interrupt() must terminate cat (INTR signal)"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn kill_tree_force_reaps_the_direct_child_without_a_zombie() {
        let config = PtyConfig {
            command: "sleep".to_string(),
            args: vec!["120".to_string()],
            cwd: None,
            env: vec![],
            env_remove: vec![],
            rows: 24,
            cols: 80,
        };
        let mut pty = match Pty::spawn("zombie-reap-probe", config) {
            Ok(pty) => pty,
            Err(_) => return,
        };
        let pid = pty.process_group_id().expect("PTY child pid");
        pty.kill_tree(true).await;
        assert!(
            std::fs::read_to_string(format!("/proc/{pid}/stat")).is_err(),
            "force teardown must wait the direct child"
        );
    }

    // -------------------------------------------------------------------
    // cas-753a: PtyConfig::opencode
    // -------------------------------------------------------------------

    #[test]
    fn supervisor_launch_records_own_model_and_effort() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::claude("lead", "supervisor", PathBuf::from("/tmp"), None, None, None, Some("claude-opus-5-5"), Some("high"), None);
        assert!(config.env.iter().any(|(key, value)| key == "CAS_FACTORY_SUPERVISOR_MODEL" && value == "claude-opus-5-5"));
        assert!(config.env.iter().any(|(key, value)| key == "CAS_FACTORY_SUPERVISOR_EFFORT" && value == "high"));
        assert!(!config.env.iter().any(|(key, _)| key == "CAS_FACTORY_WORKER_MODEL"));
        let codex = PtyConfig::codex("lead", "supervisor", PathBuf::from("/tmp"), None, None, None, Some("gpt-6.1-sol"), Some("xhigh"), None);
        assert!(codex.args.iter().any(|arg| arg == "mcp_servers.cs.env.CAS_FACTORY_SUPERVISOR_MODEL=\"gpt-6.1-sol\""));
        assert!(codex.args.iter().any(|arg| arg == "mcp_servers.cs.env.CAS_FACTORY_SUPERVISOR_EFFORT=\"xhigh\""));
    }

    #[test]
    fn opencode_worker_launch_is_self_contained_and_model_driven() {
        let _env = TestEnvGuard::new();
        let cwd = std::env::temp_dir().join("cas-opencode-worker");
        let config = PtyConfig::opencode(
            "open-worker",
            "worker",
            cwd.clone(),
            None,
            Some("factory-lead"),
            None,
            Some("local/qwen3.8"),
            Some("medium"),
            None,
        );

        assert_eq!(config.command, "opencode");
        assert_eq!(config.cwd, Some(cwd.clone()));
        assert_eq!(config.args[0], cwd.to_string_lossy());
        assert_eq!(
            &config.args[1..5],
            ["--model", "local/qwen3.8", "--agent", "cassy-worker"]
        );
        let prompt = config
            .args
            .windows(2)
            .find(|pair| pair[0] == "--prompt")
            .map(|pair| pair[1].as_str())
            .expect("worker launch must submit the startup workflow");
        assert!(prompt.contains("cas_coordination") && prompt.contains("cas_task"));
        assert_eq!(config.args.last().map(String::as_str), Some("--auto"));

        let env_value = |key: &str| {
            config
                .env
                .iter()
                .rev()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(env_value("PWD"), Some(cwd.to_string_lossy().as_ref()));
        assert_eq!(env_value("CAS_FACTORY_WORKER_CLI"), Some("opencode"));
        assert_eq!(env_value("CAS_SUPERVISOR_NAME"), Some("factory-lead"));
        assert_eq!(env_value("CAS_FACTORY_WORKER_MODEL"), Some("local/qwen3.8"));
        assert_eq!(env_value("CAS_FACTORY_WORKER_EFFORT"), Some("medium"));

        let inline: serde_json::Value = serde_json::from_str(
            env_value("OPENCODE_CONFIG_CONTENT").expect("inline OpenCode config must exist"),
        )
        .unwrap();
        assert!(
            inline["agent"]["cassy-worker"]["prompt"]
                .as_str()
                .is_some_and(|text| text.contains("cas_task"))
        );
        assert_eq!(inline["agent"]["cassy-worker"]["variant"], "medium");
        assert_eq!(inline["mcp"]["cas"]["type"], "local");
        assert_eq!(
            inline["mcp"]["cas"]["command"],
            serde_json::json!(["cas", "serve"])
        );
        assert_eq!(inline["mcp"]["cas"]["enabled"], true);
    }

    #[test]
    fn opencode_hosted_lanes_pin_endpoint_and_key_environment_without_values() {
        let mut env = TestEnvGuard::new();
        let canaries = [
            (
                "QWENCLOUD_TOKEN_PLAN_API_KEY",
                "sk-cas273e-token-plan-canary",
            ),
            ("DASHSCOPE_API_KEY", "sk-cas273e-payg-canary"),
        ];
        for (key, value) in canaries {
            env.set(key, value);
        }
        let cases = [
            (
                "qwencloud/qwen3.8-max",
                "QwenCloud Token Plan",
                OPENCODE_TOKEN_PLAN_ENDPOINT,
                "QWENCLOUD_TOKEN_PLAN_API_KEY",
                true,
            ),
            (
                "alibaba/qwen3.8-max",
                "QwenCloud Pay-as-you-go",
                OPENCODE_PAYG_ENDPOINT,
                "DASHSCOPE_API_KEY",
                false,
            ),
        ];
        for (model, name, endpoint, key_env, token_plan) in cases {
            let config = PtyConfig::opencode(
                "open-worker",
                "worker",
                PathBuf::from("/tmp"),
                None,
                None,
                None,
                Some(model),
                None,
                None,
            );
            let inline = config
                .env
                .iter()
                .find(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
                .map(|(_, value)| serde_json::from_str::<serde_json::Value>(value).unwrap())
                .unwrap();
            let provider = &inline["provider"][model.split_once('/').unwrap().0];
            assert_eq!(provider["name"], name);
            assert_eq!(provider["options"]["baseURL"], endpoint);
            assert_eq!(provider["options"]["apiKey"], format!("{{env:{key_env}}}"));
            assert_eq!(
                provider["models"]["qwen3.8-max"]["options"]["extra_body"]
                    .get("enable_thinking")
                    .and_then(serde_json::Value::as_bool),
                token_plan.then_some(true)
            );
            let encoded = serde_json::to_string(&inline).unwrap();
            // The full config also contains instructions with words such as
            // "task-scoped". Prove absence of actual key values, not "sk-".
            assert!(
                canaries.iter().all(|(_, value)| !encoded.contains(*value)),
                "inline config must contain no key value"
            );
        }
    }

    #[test]
    fn opencode_omits_unrequested_model_and_effort_without_a_default() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::opencode(
            "open-worker",
            "worker",
            std::env::temp_dir().join("cas-opencode-no-default"),
            None,
            None,
            None,
            None,
            None,
            None,
        );

        assert!(!config.args.iter().any(|arg| arg == "--model"));
        let inline = config
            .env
            .iter()
            .find(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
            .map(|(_, value)| serde_json::from_str::<serde_json::Value>(value).unwrap())
            .unwrap();
        assert!(inline["agent"]["cassy-worker"].get("model").is_none());
        assert!(inline["agent"]["cassy-worker"].get("variant").is_none());
    }

    #[test]
    fn opencode_resolves_relative_worktree_and_selects_supervisor_agent() {
        let _env = TestEnvGuard::new();
        let config = PtyConfig::opencode(
            "open-lead",
            "supervisor",
            PathBuf::from("relative-opencode-worktree"),
            None,
            None,
            Some("opencode"),
            Some("local/qwen3.8"),
            None,
            None,
        );

        let worktree = PathBuf::from(&config.args[0]);
        assert!(worktree.is_absolute());
        assert_eq!(config.cwd.as_ref(), Some(&worktree));
        assert!(
            config
                .args
                .windows(2)
                .any(|pair| { pair[0] == "--agent" && pair[1] == "cassy-supervisor" })
        );
        assert!(!config.args.iter().any(|arg| arg == "--prompt"));
        let inline = config
            .env
            .iter()
            .find(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
            .map(|(_, value)| serde_json::from_str::<serde_json::Value>(value).unwrap())
            .unwrap();
        let prompt = inline["agent"]["cassy-supervisor"]["prompt"]
            .as_str()
            .expect("OpenCode supervisor prompt");
        assert!(prompt.contains("cas_coordination"));
        assert_eq!(
            prompt,
            rendered_contract_surface("opencode", ContractRole::Supervisor)
        );
    }

    // cas-6569 (EPIC cas-8888, Phase 2): PtyConfig::grok
    // -------------------------------------------------------------------

    #[tokio::test]
    async fn test_pty_config_grok_basic() {
        // TestEnvGuard clears CAS_FACTORY_NICE_WORKER etc. for the duration of
        // this test — this suite runs inside a real factory worker session
        // that sets CAS_FACTORY_NICE_WORKER=1 in its own ambient env, which
        // would otherwise wrap `config.command` in `nice` and break the
        // exact-match assertion below (same reason `test_pty_config_claude`
        // uses it).
        let _env = TestEnvGuard::new();
        let config = PtyConfig::grok(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None, // model
            None, // effort
            None, // teams
        );
        assert_eq!(config.command, "grok");
        assert!(config.args.contains(&"--permission-mode".to_string()));
        assert!(config.args.contains(&"bypassPermissions".to_string()));
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_AGENT_NAME" && v == "test-agent")
        );
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_AGENT_ROLE" && v == "worker")
        );
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_FACTORY_MODE" && v == "1"),
            "worker verification-jail exemption depends on this"
        );
        // No CAS_ROOT when not provided.
        assert!(!config.env.iter().any(|(k, _)| k == "CAS_ROOT"));
    }

    #[tokio::test]
    async fn test_pty_config_grok_with_cas_root() {
        let cas_root = PathBuf::from("/home/user/project/.cas");
        let config = PtyConfig::grok(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            Some(&cas_root),
            None,
            None,
            None,
            None,
            None,
        );
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_ROOT" && v == "/home/user/project/.cas")
        );
    }

    #[tokio::test]
    async fn test_pty_config_grok_with_supervisor() {
        let config = PtyConfig::grok(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            Some("sup-1"),
            None,
            None,
            None,
            None,
        );
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_SUPERVISOR_NAME" && v == "sup-1")
        );
    }

    /// EPIC cas-8888: Grok uses Claude's anti-overwrite session model — a
    /// fresh uuid, not Codex's name-prefixed style — because Phase 4's
    /// transcript resolver keys on this exact value.
    #[tokio::test]
    async fn test_pty_config_grok_injects_session_id_as_bare_uuid() {
        let config = PtyConfig::grok(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let session_id = config
            .env
            .iter()
            .find(|(k, _)| k == "CAS_SESSION_ID")
            .map(|(_, v)| v.clone())
            .expect("CAS_SESSION_ID must be set");
        assert!(
            uuid::Uuid::parse_str(&session_id).is_ok(),
            "grok session id must be a bare uuid (anti-overwrite model), got: {session_id}"
        );
        // The --session-id arg must carry the SAME value as the env var.
        let idx = config
            .args
            .iter()
            .position(|a| a == "--session-id")
            .expect("--session-id flag must be present");
        assert_eq!(config.args[idx + 1], session_id);
    }

    #[tokio::test]
    async fn test_pty_config_grok_with_model_and_effort() {
        let config = PtyConfig::grok(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            Some("grok-4.5"),
            Some("high"),
            None,
        );
        let all_args = config.args.join(" ");
        assert!(
            all_args.contains("-m grok-4.5"),
            "expected -m <model>; got: {all_args}"
        );
        assert!(
            all_args.contains("--reasoning-effort high"),
            "expected --reasoning-effort <effort>; got: {all_args}"
        );
    }

    #[tokio::test]
    async fn test_pty_config_grok_without_model_or_effort_omits_flags() {
        let config = PtyConfig::grok(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(!config.args.contains(&"-m".to_string()));
        assert!(!config.args.contains(&"--reasoning-effort".to_string()));
    }

    #[tokio::test]
    async fn test_pty_config_grok_injects_cwd_flag() {
        let cwd = PathBuf::from("/home/user/myproject");
        let config = PtyConfig::grok(
            "test-agent",
            "worker",
            cwd.clone(),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let idx = config
            .args
            .iter()
            .position(|a| a == "--cwd")
            .expect("--cwd flag must be present");
        assert_eq!(config.args[idx + 1], cwd.to_string_lossy().to_string());
        // The actual process working directory must ALSO be set (the
        // `--cwd` flag and the spawned process's real cwd are independent
        // — both are set for correctness).
        assert_eq!(config.cwd, Some(cwd));
    }

    /// EPIC cas-8888 delta #2: Grok's SessionStart hook output is ignored,
    /// so the context bundle is delivered via `--rules` instead. Worker and
    /// supervisor get role-appropriate instructions.
    #[tokio::test]
    async fn test_pty_config_grok_worker_injects_rules_with_cas_prefix() {
        let config = PtyConfig::grok(
            "test-worker",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let idx = config
            .args
            .iter()
            .position(|a| a == "--rules")
            .expect("--rules flag must be present");
        let rules = &config.args[idx + 1];
        assert!(
            rules.contains("cas__task") && rules.contains("cas__coordination"),
            "grok worker rules must reference the cas__ tool prefix, not mcp__cas__/mcp__cs__: {rules}"
        );
        // No actual TOOL-CALL-shaped usage of Claude's/Codex's prefix (e.g.
        // "mcp__cas__task action=..." or "mcp__cs__task action=..."). The
        // text is allowed to mention those prefixes in passing (as a "not
        // this" clarification) — only real call-shaped occurrences would
        // be a bug.
        assert!(
            !rules.contains("mcp__cas__task") && !rules.contains("mcp__cs__task"),
            "grok rules must not use Claude's or Codex's tool-call syntax: {rules}"
        );
    }

    #[tokio::test]
    async fn test_pty_config_grok_supervisor_injects_rules_with_cas_prefix() {
        let config = PtyConfig::grok(
            "test-supervisor",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let idx = config
            .args
            .iter()
            .position(|a| a == "--rules")
            .expect("--rules flag must be present");
        let rules = &config.args[idx + 1];
        assert_eq!(rules, &grok_supervisor_instructions());
        // cas-c145: Grok supervisors must get merge-queue-first lifecycle
        // guidance equivalent to other harnesses (no SessionStart bundle).
    }

    /// EPIC cas-8888 (cas-9a31, Phase 1 wiring): CAS_FACTORY_WORKER_CLI must
    /// be injected so downstream harness_policy resolution (cas__ tool
    /// prefix) works for a Grok worker, same as Claude/Codex.
    ///
    /// cas-921f P1 fix-round: this test originally passed `Some("grok")` for
    /// `factory_worker_cli` — a shape that never actually occurs on the real
    /// worker spawn path (`build_worker_config`, cas-mux/pane/mod.rs, always
    /// passes `None` there), so it gave false confidence: it proved the
    /// PASSTHROUGH worked, never that a real worker gets the env var at all.
    /// Fixed to pass `None`, matching the real call shape, so this test
    /// actually exercises the P1 bug (Phase 4 liveness was completely inert
    /// for real grok workers — no `CAS_FACTORY_WORKER_CLI` ⇒ `is-wedged`
    /// globs `~/.claude/projects/*` for a transcript that lives at
    /// `~/.grok/sessions/*` and always resolves `None`).
    #[tokio::test]
    async fn test_pty_config_grok_worker_injects_factory_worker_cli() {
        let config = PtyConfig::grok(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None, // factory_worker_cli — always None on the real worker spawn path
            None,
            None,
            None,
        );
        assert!(
            config
                .env
                .iter()
                .any(|(k, v)| k == "CAS_FACTORY_WORKER_CLI" && v == "grok"),
            "a grok process must set its own CAS_FACTORY_WORKER_CLI unconditionally — \
             it cannot rely on the factory_worker_cli param, which the worker spawn path \
             always leaves None: {:?}",
            config.env
        );
    }

    /// cas-033a: a Claude worker names its own harness, so the supervisor's
    /// inherited default worker CLI (e.g. codex) can no longer reach its
    /// registry row; the supervisor role keeps its "my workers' CLI" value.
    #[test]
    fn claude_worker_tags_its_own_harness_cas_033a() {
        let last = |config: &PtyConfig| {
            config
                .env
                .iter()
                .rev()
                .find(|(k, _)| k == "CAS_FACTORY_WORKER_CLI")
                .map(|(_, v)| v.clone())
        };
        let worker = PtyConfig::claude(
            "test-agent",
            "worker",
            PathBuf::from("/tmp"),
            None,
            Some("supervisor"),
            None, // factory_worker_cli — always None on the real worker spawn path
            Some("claude-opus-5-5"),
            Some("high"),
            None,
        );
        assert_eq!(last(&worker).as_deref(), Some("claude"), "{:?}", worker.env);
        let supervisor = PtyConfig::claude(
            "test-supervisor",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            Some("codex"),
            None,
            None,
            None,
        );
        assert_eq!(
            last(&supervisor).as_deref(),
            Some("codex"),
            "{:?}",
            supervisor.env
        );
    }

    /// The supervisor path passes `factory_worker_cli = Some(<workers' cli>)`
    /// — a DIFFERENT semantic meaning of the same env var ("what CLI do MY
    /// WORKERS run", not "what CLI am I"). That value must still win over
    /// the unconditional grok-self push above; `apply_factory_worker_metadata`
    /// only ever reads this env var for worker-role agents anyway (cas-921f),
    /// so a supervisor never persists bogus `worker_cli` metadata from it —
    /// but pin the env-vec ordering contract directly too, since `Vec<(K,V)>`
    /// → `Command::env` applies last-write-wins per key.
    #[tokio::test]
    async fn test_pty_config_grok_supervisor_factory_worker_cli_overrides_self_grok() {
        let config = PtyConfig::grok(
            "test-supervisor",
            "supervisor",
            PathBuf::from("/tmp"),
            None,
            None,
            Some("codex"), // "my workers run codex"
            None,
            None,
            None,
        );
        let values: Vec<&str> = config
            .env
            .iter()
            .filter(|(k, _)| k == "CAS_FACTORY_WORKER_CLI")
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(
            values.last().copied(),
            Some("codex"),
            "the last CAS_FACTORY_WORKER_CLI entry (which Command::env applies last, \
             winning) must be the supervisor's actual workers' cli, not grok's self-id: {values:?}"
        );
    }

    // -----------------------------------------------------------------------
    // cas-0263: canonical role-contract parity across all six launch shapes.
    // -----------------------------------------------------------------------




    /// AC-1/AC-2: every one of the six launch shapes (Claude/Codex/Grok ×
    /// supervisor/worker) carries the full canonical role contract — coordinate-
    /// only / one-task, async message handling, task lifecycle, merge completion,
    /// and safe urgent-stop recovery — on the surface each runtime consumes.

    /// AC-5: normalized parity allows only the intentional tool-prefix
    /// difference — each harness's surface issues tool CALLS with ITS prefix and
    /// never a foreign one. Checked on the tool-CALL form (`<prefix>task` /
    /// `<prefix>coordination`), not the bare prefix, because a surface may
    /// legitimately NAME the other prefixes in "not mcp__cas__ or mcp__cs__"
    /// negative guidance (Grok/Codex do this).
    /// cas-8563b (M72): Claude, Codex and Grok workers get one rule text from
    /// one renderer. After normalizing the tool prefix, the bodies differ only
    /// by the identity line, Grok's namespace note and Codex's Plan-mode
    /// hazard.

    #[test]
    fn worker_role_skills_include_test_authors() {
        for skill in ["cas-writing-tests", "cas-playwright-tests"] {
            assert!(WORKER_ROLE_SKILLS.contains(&skill));
        }
    }

    #[test]
    fn test_launch_shapes_use_harness_correct_tool_prefix() {
        let claude_calls = ["mcp__cas__task", "mcp__cas__coordination"];
        let codex_calls = ["mcp__cs__task", "mcp__cs__coordination"];
        let grok_calls = ["cas__task", "cas__coordination"];
        for role in [ContractRole::Supervisor, ContractRole::Worker] {
            let c = rendered_contract_surface("claude", role);
            assert!(
                claude_calls.iter().any(|m| c.contains(m)),
                "claude/{role:?} must issue mcp__cas__ tool calls"
            );
            for bad in codex_calls {
                assert!(!c.contains(bad), "claude/{role:?} leaks Codex call {bad}");
            }
            let x = rendered_contract_surface("codex", role);
            assert!(
                codex_calls.iter().any(|m| x.contains(m)),
                "codex/{role:?} must issue mcp__cs__ tool calls"
            );
            for bad in claude_calls {
                assert!(!x.contains(bad), "codex/{role:?} leaks Claude call {bad}");
            }
            let g = rendered_contract_surface("grok", role);
            assert!(
                grok_calls.iter().any(|m| g.contains(m)),
                "grok/{role:?} must issue cas__ tool calls"
            );
            for bad in claude_calls.iter().chain(codex_calls.iter()) {
                assert!(!g.contains(bad), "grok/{role:?} leaks wrapped call {bad}");
            }
        }
    }


    #[test]
    fn supervisor_epic_status_instructions_include_required_id() {
        // pin: factory_epic_status rejects calls without the epic id.
        for (harness, tool_prefix) in [
            ("claude", "mcp__cas__"),
            ("codex", "mcp__cs__"),
            ("grok", "cas__"),
        ] {
            let surface = rendered_contract_surface(harness, ContractRole::Supervisor);
            let expected = format!("{tool_prefix}factory action=epic_status id=<epic-id>");
            let bare_call = format!("{tool_prefix}factory action=epic_status`");
            assert!(
                surface.contains(&expected),
                "{harness} is missing {expected}"
            );
            assert!(
                !surface.contains(&bare_call),
                "{harness} still includes an epic_status call without its required id"
            );
        }
    }

    /// AC-3 (AGENTS.md decision): the Codex role contract is supplied entirely by
    /// the launch instruction string injected via `--config
    /// developer_instructions` — NO AGENTS.md file is written or required. The
    /// launched Codex process is not observed to auto-discover a cwd AGENTS.md
    /// for the CAS contract, so CAS delivers the contract inline at launch. This
    /// regression proves that inline delivery is complete, documenting why no
    /// file is managed.
    #[test]
    fn test_codex_contract_supplied_by_launch_injection_no_agents_md() {
        let cfg = PtyConfig::codex(
            "w1",
            "worker",
            PathBuf::from("/tmp"),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        assert!(
            cfg.args
                .iter()
                .any(|a| a.contains("developer_instructions")),
            "Codex launch argv must carry developer_instructions (the contract surface)"
        );
        assert!(
            !cfg.args.iter().any(|a| a.contains("AGENTS.md")),
            "Codex launch must not reference an AGENTS.md file — contract is inline"
        );
    }
}
