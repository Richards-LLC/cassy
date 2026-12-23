//! Cassy hook handling: the harness hook events (session lifecycle, tool
//! guards, prompt capture and factory inbox surfacing) behind `cas hook`.
//!
//! Workflow (layer 3). Workspace dependencies are limited to layers 1–2, `cas-delivery`, `cas-sessions` and
//! `cas-workflow`. Only `cas` may depend on this crate.
//!
//! Run `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p cas-hooks --lib -E 'test(=scorer::tests::test_context_query_with_task)'`.
//!
//! `cas` re-exports this crate as `cas::hooks`. Calls that belong to the `cas`
//! application (the CLI, MCP services and the factory daemon) go through the
//! [`integration::HooksHost`] the application installs at startup.
//!
//! # Architecture
//!
//! This crate re-exports core types from `cas-core::hooks` and provides
//! wrappers that handle store opening and configuration loading.
//!
//! # Supported Hooks
//!
//! - **SessionStart**: Injects relevant context at session start
//! - **SessionEnd**: Marks observations for extraction
//! - **Stop**: Generates session summary when agent finishes
//! - **SubagentStop**: Cleans up subagent leases when subagent finishes
//! - **PostToolUse**: Captures interesting tool interactions as observations
//! - **UserPromptSubmit**: Factory context delivery and prompt capture
//!
//! # Usage
//!
//! ```bash
//! # Handle a hook event (reads JSON from stdin)
//! cas hook SessionStart
//! ```

#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
#![cfg_attr(test, allow(clippy::disallowed_methods))]

use cas_delivery::{
    ci_waste, db_branch, factory_context_reset, factory_hook_canary, factory_permission_relay,
    factory_standby, maintenance_jobs, peer_ask_gate, qa_seed,
};
use cas_factory_ops::{
    agent_model, fs_space, gates, prompt_revalidation, qa_pass, qa_registry, worktree,
};
use cas_project::{hybrid_search, memory_recall, store};
use cas_runtime::{
    bounded_process, builtins, config, error, gh_graphql, git_log, harness_policy, internal_llm,
    light_lane, otel, timings,
};
use cas_types as types;
use cas_workflow::{
    agent_id, backlog_hygiene, cloud, deterministic_red, factory_binary_skew, factory_isolation,
    factory_worker_check, qa_post_release, quality_ledger, state_snapshot, supervisor_auto_clear,
    supervisor_continuity, supervisor_notices, task_ownership,
};

#[cfg(test)]
use cas_runtime::test_paths;
#[cfg(any(test, feature = "test-support"))]
use cas_runtime::test_env_guard;

#[cfg(test)]
#[path = "../../cas-core/src/test_child.rs"]
mod test_child;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod unit_test_process {
    // The loader calls this before the test harness starts any test threads.
    #[used]
    #[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
    #[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
    static INIT: extern "C" fn() = mark_unit_test_process;

    extern "C" fn mark_unit_test_process() {
        cas_runtime::mark_unit_test_process();
    }

    #[test]
    fn runtime_recognizes_cas_hooks_unit_test_process() {
        assert!(cas_runtime::in_unit_test_process());
    }
}

mod context;
mod handoff_updates;
#[doc(hidden)]
pub mod integration;
pub mod delivery_provenance;
pub mod handlers;
pub mod operation_lessons;
pub mod scorer;
pub mod transcript;
pub mod session_start_fallback;
pub(crate) mod tool_card;
pub(crate) mod tool_output_cap;
pub mod turn_context;

// Re-export types from cas-core
pub use cas_core::hooks::{
    // Context scoring
    BasicContextScorer,
    ContextItem,
    ContextItemType,
    ContextQuery,
    ContextScorer,
    ContextStats,
    ContextStores,
    // Config trait
    DefaultHooksConfig,
    // Types
    HookInput,
    HookOutput,
    HookSpecificOutput,
    HooksConfig,
    PlanModeConfig,
    // Caching
    RuleMatchCache,
    SurfacedItemCallback,
    // Context building (with stores)
    build_context_with_stores,
    build_plan_context_with_stores,
    // Utilities
    estimate_tokens,
    rule_matches_path,
    token_display,
    truncate,
};

// Re-export CLI scorers
pub use scorer::HybridContextScorer;

// Re-export transcript functions from cas-core
pub use cas_core::hooks::transcript::{
    ContentBlock, TranscriptEntry, TranscriptMessage, check_promise_in_transcript,
    get_last_assistant_text,
};

pub use context::build_context_with_scope;
#[cfg(any(test, feature = "test-support"))]
pub use context::{build_mcp_tools_section, current_hostname_tag};
#[cfg(any(test, feature = "test-support"))]
pub use tool_card::session_start_card;

// Re-export CLI-specific wrappers
pub use context::{
    build_context, build_context_ai, build_context_with_token_budget, build_plan_context,
};

// Re-export handlers
pub use handlers::{
    get_session_files, handle_message_display, handle_notification, handle_permission_request,
    handle_post_tool_use, handle_pre_compact, handle_pre_tool_use, handle_session_end,
    handle_session_start, handle_stop, handle_subagent_start, handle_subagent_stop,
    handle_user_prompt_submit, handle_verifier_spawn_cleanup,
};

use std::ops::Deref;
use std::path::Path;

use crate::error::MemError;
use crate::store::find_cas_root;

/// Process-wide mutex for tests that mutate `CAS_AGENT_ROLE` or any other env
/// var read by Cassy hook handlers.
///
/// All test modules that call `std::env::set_var("CAS_AGENT_ROLE", …)` (or any
/// `CAS_*` var) must hold this guard for the duration of the test.  Per-module
/// static mutexes silently fail to coordinate with each other, so two tests in
/// different modules (e.g. `close_ops`, `pre_tool`, `handlers_tests`) can race
/// on the same env var.  A single shared lock eliminates the race.
///
/// Poison-tolerant: if a test panics while holding the lock, the next test
/// recovers the guard via `into_inner()` instead of propagating the poison.
///
/// Usage: `let _g = crate::test_env_lock();`
#[cfg(test)]
pub(crate) fn test_env_lock() -> std::sync::MutexGuard<'static, ()> {
    crate::test_env_guard::test_env_lock()
}

/// Route a hook event to its handler
///
/// This is the single entry point that resolves cas_root once and passes it
/// to all handlers, eliminating redundant find_cas_root() calls.
pub fn handle_hook(event_name: &str, input: HookInput) -> Result<HookOutput, MemError> {
    handle_hook_with_root(event_name, input, || find_cas_root().ok())
}

pub fn handle_hook_with_root<R: Deref<Target = Path>>(
    event_name: &str,
    mut input: HookInput,
    resolve_root: impl FnOnce() -> Option<R>,
) -> Result<HookOutput, MemError> {
    // Cassy-owned headless model calls are implementation details, not user
    // sessions. Their prompts must never be captured as memory and their
    // short-lived harnesses must never register as factory workers.
    if crate::internal_llm::is_internal_invocation() {
        return Ok(HookOutput::empty());
    }

    let cas_root = resolve_root();

    // A headless review can inherit every factory identity variable. Reject
    // its lifecycle before normalizing the native thread ID or writing any
    // parent activity, registration, model observation or SessionEnd cleanup.
    // Permission hooks must always run their normal policy handlers, including
    // for a nested process. An empty output here would silently allow tools.
    if !matches!(event_name, "PreToolUse" | "PermissionRequest")
        && let FactoryOwnership::Foreign(error) = factory_ownership(cas_root.as_deref())
    {
        tracing::warn!(%error, "ignoring nested harness hook for another factory process");
        return Ok(HookOutput::empty());
    }

    normalize_native_factory_session(&mut input);

    // The harness submits a raw prompt string. The delivery authority records
    // a one-shot typed envelope keyed to that exact string before it injects
    // machine traffic. Consume the envelope before prompt capture; do not
    // recover provenance by parsing its human-facing rendered text.
    if event_name == "UserPromptSubmit" && input.machine_prompt_provenance.is_none() {
        input.machine_prompt_provenance = cas_root
            .as_deref()
            .and_then(|root| {
                input
                    .submitted_prompt()
                    .and_then(|prompt| {
                        std::env::var("CAS_AGENT_NAME")
                            .ok()
                            .and_then(|recipient| {
                                delivery_provenance::consume(root, &recipient, prompt)
                            })
                    })
            });
    }

    let result = match event_name {
        "SessionStart" => handle_session_start(&input, cas_root.as_deref()),
        "SessionEnd" => handle_session_end(&input, cas_root.as_deref()),
        "Stop" => handle_stop(&input, cas_root.as_deref()),
        "SubagentStart" => handle_subagent_start(&input, cas_root.as_deref()),
        "SubagentStop" => handle_subagent_stop(&input, cas_root.as_deref()),
        "PostToolUse" => handle_post_tool_use(&input, cas_root.as_deref())
            .map(|output| tool_output_cap::cap_bash_result(output, &input)),
        "PostToolUseFailure" | "PermissionDenied" => {
            handle_verifier_spawn_cleanup(&input, cas_root.as_deref())
        }
        "PreToolUse" => handle_pre_tool_use(&input, cas_root.as_deref()),
        "UserPromptSubmit" => handle_user_prompt_submit(&input, cas_root.as_deref()),
        "PermissionRequest" => handle_permission_request(&input, cas_root.as_deref()),
        "Notification" => handle_notification(&input, cas_root.as_deref()),
        "PreCompact" => handle_pre_compact(&input, cas_root.as_deref()),
        "MessageDisplay" => handle_message_display(&input, cas_root.as_deref()),
        _ => {
            // Unknown hook, just pass through
            Ok(HookOutput::empty())
        }
    };
    // SessionStart records its launch model at registration. Repeating it here
    // would overwrite a /model switch made while the handler was still running.
    if event_name != "SessionStart"
        && result.is_ok()
        && let Some(root) = cas_root.as_deref()
    {
        crate::agent_model::record_hook(root, event_name, &input);
    }
    if event_name == "UserPromptSubmit" && result.is_ok() {
        if let Some(root) = cas_root.as_deref() {
            turn_context::record_prompt_hook(root, &input);
        }
    }
    result
}

/// Who owns this factory hook's `CAS_SESSION_ID`.
pub enum FactoryOwnership {
    /// Not a factory hook, so there is no session to own.
    NotFactory,
    /// No agent store could be read, so ownership is unknown.
    Unverified,
    /// This hook's harness owns the session with exactly this ID, or is its
    /// first user.
    Owned(String),
    /// The agent store refused this harness as the session's owner.
    Foreign(cas_store::StoreError),
}

/// Checks this factory hook's harness against the owner registered for
/// `CAS_SESSION_ID` in the agent store under `cas_root`.
pub fn factory_ownership(cas_root: Option<&Path>) -> FactoryOwnership {
    if cas_core::env_overlay::var("CAS_FACTORY_MODE").as_deref() != Ok("1") {
        return FactoryOwnership::NotFactory;
    }
    let Some(id) = cas_core::env_overlay::var("CAS_SESSION_ID")
        .ok()
        .filter(|id| !id.trim().is_empty())
    else {
        return FactoryOwnership::NotFactory;
    };
    let Some(store) = cas_root.and_then(|root| crate::store::open_agent_store(root).ok()) else {
        return FactoryOwnership::Unverified;
    };
    match integration::ensure_factory_process_owner(
        store.as_ref(),
        &id,
        Some(hook_harness_pid()),
        None,
    ) {
        Ok(()) => FactoryOwnership::Owned(id),
        Err(error) => FactoryOwnership::Foreign(error),
    }
}

// Use the same PID for ownership, SessionStart registration and SessionEnd.
// agy may invoke the hook through more than one shell. Stop at the nearest
// harness or unknown executable so a reviewer cannot borrow its ancestor.
fn hook_harness_pid() -> u32 {
    #[cfg(unix)]
    if is_agy_hook() {
        let parent = std::os::unix::process::parent_id();
        return agent_id::agy_harness_above_wrappers(parent).unwrap_or(parent);
    }
    agent_id::get_cc_pid_for_hook()
}

/// cas-d0fe: a Codex factory pane's native hook `session_id` is its thread
/// UUID, and an agy pane's is the conversation id it mints, while Cassy
/// registered the pane under `CAS_SESSION_ID` (Claude panes are launched with
/// `--session-id`, so for them the two coincide). Using the registered id for
/// every event keeps a SessionStart from minting a second agent row under the
/// same name, and keeps Stop/SessionEnd acting on the identity the factory
/// knows.
fn normalize_native_factory_session(input: &mut HookInput) {
    let var = |key: &str| cas_core::env_overlay::var(key).ok();
    if var("CAS_HOOK_HARNESS")
        .is_some_and(|value| ["codex", "agy"].iter().any(|harness| value.eq_ignore_ascii_case(harness)))
        && var("CAS_FACTORY_MODE").as_deref() == Some("1")
        && let Some(session_id) = var("CAS_SESSION_ID").filter(|id| !id.trim().is_empty())
    {
        input.session_id = session_id;
    }
}

/// True when this hook runs for an agy pane. agy shows the model a hook's
/// context only for its turn-start (PreInvocation) and SessionStart replies,
/// so mail drained at an agy PostToolUse would be receipted and never seen.
pub(crate) fn is_agy_hook() -> bool {
    cas_core::env_overlay::var("CAS_HOOK_HARNESS")
        .is_ok_and(|harness| harness.eq_ignore_ascii_case("agy"))
}

#[cfg(test)]
mod internal_llm_tests {
    use super::*;
    use crate::test_env_guard::TestEnvGuard;

    #[test]
    fn storeless_session_start_does_not_write_to_parent_store() {
        let temp = tempfile::tempdir().unwrap();
        let parent_store = crate::store::init_cas_dir(temp.path()).unwrap();
        let repo = temp.path().join("child");
        std::fs::create_dir_all(&repo).unwrap();
        let result = handle_session_start(
            &HookInput {
                session_id: "storeless-session".into(),
                cwd: repo.to_string_lossy().into_owned(),
                hook_event_name: "SessionStart".into(),
                ..HookInput::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            serde_json::to_value(HookOutput::empty()).unwrap()
        );
        let agents = crate::store::open_agent_store(&parent_store).unwrap();
        assert!(agents.list(None).unwrap().is_empty());
    }

    #[test]
    fn an_agy_factory_hook_acts_on_the_cas_session_not_its_conversation_id() {
        let mut env = TestEnvGuard::temp_home();
        env.set("CAS_HOOK_HARNESS", "agy");
        env.set("CAS_FACTORY_MODE", "1");
        env.set("CAS_SESSION_ID", "agy-quiet-wren-12-registered");
        for event in ["SessionStart", "UserPromptSubmit"] {
            let mut input = HookInput {
                hook_event_name: event.into(),
                session_id: "0c9e2f1a-conversation".into(),
                ..HookInput::default()
            };
            normalize_native_factory_session(&mut input);
            assert_eq!(input.session_id, "agy-quiet-wren-12-registered");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wrapped_agy_hook_stops_at_the_nearest_harness() {
        use std::io::BufRead;
        use std::process::Stdio;
        let dir = tempfile::tempdir().unwrap();
        let agy = dir.path().join("agy");
        std::os::unix::fs::symlink("/bin/sh", &agy).unwrap();
        let mut child = crate::bounded_process::Command::new(&agy)
            .env("INNER", "echo $$; read a")
            .env("OUTER", r#"sh -c "$INNER"; read b"#)
            .args(["-c", r#""$0" -c 'echo $$; sh -c "$OUTER"; read c'; read d"#])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn().unwrap();
        let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let mut pid = || lines.next().unwrap().unwrap().parse::<u32>().unwrap();
        let nested = pid();
        let wrapper = pid();
        let owner = agent_id::agy_harness_above_wrappers(wrapper).unwrap();
        drop(child.stdin.take());
        child.wait().unwrap();
        assert_eq!(owner, nested);
        assert_ne!(owner, child.id());
    }

    #[test]
    fn internal_model_hooks_create_neither_agents_nor_prompt_memories() {
        let project = tempfile::tempdir().expect("project");
        let cas_root = crate::store::init_cas_dir(project.path()).expect("cas root");
        let mut env = TestEnvGuard::with_optional_vars(&[
            ("CAS_ROOT", Some(cas_root.to_str().expect("utf8 cas root"))),
            (crate::internal_llm::INTERNAL_LLM_ENV, Some("1")),
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_AGENT_NAME", Some("parent-worker")),
            ("CAS_SESSION_ID", Some("parent-session")),
            ("CAS_FACTORY_MODE", Some("1")),
        ]);

        let analyzer = "Analyze this user prompt and determine if it expresses a coding preference or rule that should be remembered.";
        let internal_session = HookInput {
            session_id: "nested-child-session".into(),
            cwd: project.path().to_string_lossy().into_owned(),
            hook_event_name: "SessionStart".into(),
            source: Some("startup".into()),
            ..HookInput::default()
        };
        handle_hook("SessionStart", internal_session).expect("internal session start");
        handle_hook(
            "UserPromptSubmit",
            HookInput {
                session_id: "nested-child-session".into(),
                cwd: project.path().to_string_lossy().into_owned(),
                hook_event_name: "UserPromptSubmit".into(),
                user_prompt: Some(analyzer.into()),
                ..HookInput::default()
            },
        )
        .expect("internal prompt hook");

        let agents = crate::store::open_agent_store(&cas_root).expect("agent store");
        assert!(agents.list(None).expect("agents").is_empty());
        let memories = crate::store::open_store(&cas_root).expect("memory store");
        assert!(memories.list().expect("memories").is_empty());
        let prompts = crate::store::open_prompt_store(&cas_root).expect("prompt store");
        assert!(prompts.list_by_session("nested-child-session", 10).unwrap().is_empty());
        let events = crate::store::open_event_store(&cas_root).expect("event store");
        assert!(
            events
                .list_recent(20)
                .expect("internal activity")
                .is_empty(),
            "nested SessionStart/UserPromptSubmit must emit neither registration nor memory activity"
        );

        env.remove(crate::internal_llm::INTERNAL_LLM_ENV);
        env.remove("CAS_AGENT_ROLE");
        env.remove("CAS_AGENT_NAME");
        env.remove("CAS_SESSION_ID");
        env.remove("CAS_FACTORY_MODE");
        handle_hook(
            "UserPromptSubmit",
            HookInput {
                session_id: "real-user-session".into(),
                cwd: project.path().to_string_lossy().into_owned(),
                hook_event_name: "UserPromptSubmit".into(),
                user_prompt: Some(
                    "Please implement durable user memory capture for this project.".into(),
                ),
                ..HookInput::default()
            },
        )
        .expect("real prompt hook");
        assert!(memories.list().expect("stored memories").is_empty());
        let attributed = prompts.list_by_session("real-user-session", 10).unwrap();
        assert_eq!(attributed.len(), 1);
        assert_eq!(
            attributed[0].content,
            "Please implement durable user memory capture for this project."
        );
        assert!(
            events
                .list_recent(20)
                .expect("real activity")
                .iter()
                .all(|event| event.event_type != crate::types::EventType::MemoryStored)
        );
    }
}

// ── Shared test helpers ────────────────────────────────────────────────────
//
// A single process-wide mutex for tests that mutate env vars (`CAS_AGENT_ROLE`,
// `CAS_FACTORY_MODE`, `CAS_CLONE_PATH`, etc.).  All test modules that touch
// these vars must acquire this lock so they don't race with each other.
//
// Usage:
//   let _g = crate::test_env_lock();
//
// Or via a module-local wrapper (preferred for readability):
//   fn env_lock() -> std::sync::MutexGuard<'static, ()> { crate::test_env_lock() }
//
// NOTE: the canonical `test_env_lock` is defined once above (before `handle_hook`).
// A duplicate copy landed here via the cross-branch epic merge (guards A2 + surface R2
// both added it independently); the redundant definition was removed during assembly.

/// Tests that need nothing from the `cas` application.
#[cfg(test)]
mod hooks_tests;

/// Fixtures `cas` shares with these tests.
#[cfg(any(test, feature = "test-support"))]
pub mod test_fixtures;
