//! `crates/cas-factory-runtime/src/factory/app/mod.rs` keeps the fixtures; these tests need the installed program.

use cas_types::{Entry, Task, TaskStatus};
use crate::test_env_guard::TestEnvGuard;
use crate::ui::factory::app::{queue_codex_worker_intro_prompt, queue_supervisor_intro_prompt, queue_supervisor_restart_prompt};

/// cas-0263: the Claude launch surface is the queued intro prompt (Claude has
/// no --rules/developer_instructions flag). This drives the ACTUAL enqueue
/// path and proves the queued prompt carries the full canonical role
/// contract — the Claude supervisor previously got nothing here, the worker
/// only a skill pointer.
#[test]
fn test_claude_intro_prompts_carry_full_role_contract() {
    use crate::store::detect::open_prompt_queue_store;

    let tmp = tempfile::tempdir().unwrap();
    let cas_dir = tmp.path();

    queue_supervisor_intro_prompt(
        cas_dir,
        "sup",
        cas_mux::SupervisorCli::Claude,
        &["worker-a".to_string()],
        None,
        None,
    );
    queue_codex_worker_intro_prompt(cas_dir, "worker-a", cas_mux::SupervisorCli::Claude);
    // cas-131a: an over-budget startup row leaves the inline hook path
    // (the quiet-factory soak doubled its idle passes). The largest plain
    // row is a restart naming a default factory's 8 longest worker names.
    let names: Vec<String> = (90..98).map(|n| format!("watchful-cardinal-{n}")).collect();
    queue_supervisor_restart_prompt(cas_dir, "sup-next", cas_mux::SupervisorCli::Claude, &names, "s2", "f1");

    let queue = open_prompt_queue_store(cas_dir).unwrap();

    let sup = queue.peek_for_targets(&["sup"], None, 10).unwrap();
    assert_eq!(
        sup.len(),
        1,
        "Claude supervisor must receive a launch intro"
    );
    assert!(sup[0].prompt.starts_with(&cas_mux::claude_supervisor_contract("worker-a")));
    let restart = &queue.peek_for_targets(&["sup-next"], None, 10).unwrap()[0].prompt;
    let shown = restart.split("\n\n<cas-session-start-fallback>").next().unwrap();
    let framed = format!("[cas #1234567 agent-authored 120s first] [12:00 PM ET]\n{shown}");
    assert!(cas_store::fits_hook_surface(&framed), "{} chars", framed.chars().count());

    let wrk = queue.peek_for_targets(&["worker-a"], None, 10).unwrap();
    assert_eq!(wrk.len(), 1, "Claude worker must receive a launch intro");
    assert_eq!(wrk[0].prompt, cas_mux::claude_worker_contract("worker-a"));
}

/// cas-2085 / GH #290: Claude 2.1.231 did not dispatch SessionStart for a
/// live factory supervisor even though its custom config dir and per-team
/// `--settings` file both contained the hook. The guaranteed launch-time
/// intro prompt must therefore carry the context bundle as a fallback.
#[test]
fn claude_custom_config_supervisor_intro_carries_context_fallback() {
    use crate::store::{detect::open_prompt_queue_store, init_cas_dir, open_store};

    let project = tempfile::tempdir().unwrap();
    let cas_dir = init_cas_dir(project.path()).unwrap();
    let custom_config = project.path().join(".claude-support@example.test");
    let _guard = TestEnvGuard::with_vars(&[(
        "CLAUDE_CONFIG_DIR",
        custom_config.to_str().expect("UTF-8 config dir"),
    )]);

    let ranked_memory = "custom profile ambient memory sentinel";
    open_store(&cas_dir)
        .unwrap()
        .add(&Entry::new(
            "ambient-launch-shape".to_string(),
            ranked_memory.to_string(),
        ))
        .unwrap();

    queue_supervisor_intro_prompt(
        &cas_dir,
        "sup",
        cas_mux::SupervisorCli::Claude,
        &[],
        Some("custom-config-factory"),
        Some("custom-config-factory"),
    );
    queue_supervisor_intro_prompt(
        &cas_dir,
        "sup",
        cas_mux::SupervisorCli::Claude,
        &[],
        Some("custom-config-factory"),
        Some("custom-config-factory"),
    );

    let queue = open_prompt_queue_store(&cas_dir).unwrap();
    let rows = queue
        .peek_for_targets(&["sup"], Some("custom-config-factory"), 10)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].prompt.matches("<cas-session-start-fallback>").count(),
        1,
        "startup fallback must appear once in the deduplicated envelope"
    );
    // The fallback is the SessionStart bundle for a launch whose hook did
    // not fire, so it carries what SessionStart carries. Since cas-71b2
    // that is the pull pointer, not a preloaded ranked memory list: the
    // list was measured unopened, and `search action=context` returns it.
    let prompt = &rows[0].prompt;
    assert!(
        cas_core::hooks::context::MEMORY_PULL_POINTER
            .lines()
            .next()
            .is_some_and(|heading| prompt.contains(heading)),
        "custom-config supervisor launch must receive the session-start context even when Claude skips SessionStart: {prompt}"
    );
    assert!(
        !prompt.contains(ranked_memory),
        "the fallback must match SessionStart and not preload ranked memories: {prompt}"
    );
}

/// Grok discards SessionStart hook stdout. Its queued startup intro is the
/// harness-specific delivery path, so it must carry both the explicit
/// supervisor skills and the saved session handoff.
#[test]
fn grok_supervisor_intro_carries_handoff_and_supervisor_skills() {
    use crate::store::{
        detect::open_prompt_queue_store, init_cas_dir, open_store, open_task_store_local,
    };

    let project = tempfile::tempdir().unwrap();
    let cas_dir = init_cas_dir(project.path()).unwrap();
    let _env =
        TestEnvGuard::with_optional_vars(&[(crate::internal_llm::INTERNAL_LLM_ENV, None)]);
    let mut task = Task::new(
        "cas-grok-launch".to_string(),
        "Coordinate Grok release recovery audit".to_string(),
    );
    task.status = TaskStatus::InProgress;
    open_task_store_local(&cas_dir).unwrap().add(&task).unwrap();
    let mut entry = Entry::new(
        "grok-supervisor-handoff".to_string(),
        "Operator prefers Grok release recovery audit receipts that preserve intent".to_string(),
    );
    entry.title = Some("Current Grok release recovery guidance".to_string());
    entry.entry_type = crate::types::EntryType::Learning;
    entry.tags = vec!["handoff".to_string(), "role:supervisor".to_string()];
    let author = crate::types::Agent::new_with_role("grok-sup-session".into(), "grok-sup".into(), crate::types::AgentRole::Supervisor);
    cas_core::memory::handoff::HandoffLineage::for_agent(&author).stamp(&mut entry);
    entry.importance = 0.95;
    open_store(&cas_dir).unwrap().add(&entry).unwrap();

    queue_supervisor_intro_prompt(
        &cas_dir,
        "grok-sup",
        cas_mux::SupervisorCli::Grok,
        &[],
        Some("grok-session-start"),
        Some("grok-factory-session"),
    );

    let queue = open_prompt_queue_store(&cas_dir).unwrap();
    let rows = queue
        .peek_for_targets(&["grok-sup"], Some("grok-factory-session"), 10)
        .unwrap();
    assert_eq!(rows.len(), 1);
    let prompt = &rows[0].prompt;
    assert!(
        prompt.contains("grok-supervisor-handoff"),
        "Grok startup must retain the saved handoff: {prompt}"
    );
    for skill in ["cas-supervisor", "cas-supervisor-checklist"] {
        assert!(
            prompt.contains(skill),
            "Grok's SessionStart payload must load {skill}: {prompt}"
        );
    }
}

#[test]
fn agy_supervisor_queued_context_names_the_agy_tool_prefix() {
    use crate::store::{detect::open_prompt_queue_store, init_cas_dir};

    let project = tempfile::tempdir().unwrap();
    let cas_dir = init_cas_dir(project.path()).unwrap();
    let _env = TestEnvGuard::with_optional_vars(&[
        (crate::internal_llm::INTERNAL_LLM_ENV, None),
        ("CAS_AGENT_ROLE", None),
        ("CAS_FACTORY_WORKER_CLI", None),
    ]);

    queue_supervisor_intro_prompt(
        &cas_dir,
        "agy-sup",
        cas_mux::SupervisorCli::Agy,
        &[],
        Some("agy-session-start"),
        Some("agy-factory-session"),
    );

    let rows = open_prompt_queue_store(&cas_dir)
        .unwrap()
        .peek_for_targets(&["agy-sup"], Some("agy-factory-session"), 10)
        .unwrap();
    assert_eq!(rows.len(), 1);
    let (_, context) = rows[0].prompt.split_once("<cas-queued-session-start>").unwrap();
    assert!(context.contains("`mcp_cas_task`"), "{context}");
    assert!(!context.contains("mcp__cas__"), "{context}");
}
