//! Hook tests from `crates/cas-hooks/src/lib.rs` that need the `cas` application.

use crate::hooks::::*;
use crate::test_env_guard::TestEnvGuard;

#[test]
fn codex_factory_session_start_registers_only_the_cas_session_identity_cas_d0fe() {
    let project = tempfile::tempdir().expect("project");
    let cas_root = crate::store::init_cas_dir(project.path()).expect("cas root");
    let mut env = TestEnvGuard::temp_home();
    for (key, value) in [
        ("CAS_ROOT", Some(cas_root.to_str().expect("utf8 cas root"))),
        ("CAS_HOOK_HARNESS", Some("codex")),
        ("CAS_FACTORY_MODE", Some("1")),
        ("CAS_AGENT_ROLE", Some("supervisor")),
        ("CAS_AGENT_NAME", Some("true-leopard-45")),
        ("CAS_SESSION_ID", Some("codex-true-leopard-45-registered")),
        (crate::internal_llm::INTERNAL_LLM_ENV, None),
    ] {
        match value {
            Some(value) => env.set(key, value),
            None => env.remove(key),
        }
    }
    // Codex 0.163 sends its thread UUID as the hook session_id.
    let output = handle_hook(
        "SessionStart",
        HookInput {
            session_id: "01a14bb6-a0a5-75c1-ac0f-cb08b8ea56a5".into(),
            cwd: project.path().to_string_lossy().into_owned(),
            hook_event_name: "SessionStart".into(),
            source: Some("startup".into()),
            ..HookInput::default()
        },
    )
    .expect("codex session start");
    // Codex 0.165 rejects unknown fields in its native SessionStart schema.
    let wire = serde_json::to_value(&output).expect("hook JSON");
    let fields = wire["hookSpecificOutput"].as_object().expect("session output");
    assert_eq!(fields.len(), 2, "Codex accepts only hookEventName/additionalContext: {fields:?}");
    let Some(HookSpecificOutput::SessionStart { additional_context, .. }) =
        output.hook_specific_output
    else {
        panic!("Codex startup must return session guidance");
    };
    // pin: Codex's explicit skill syntax must be directly usable at startup.
    let hint = additional_context
        .lines()
        .find(|line| line.starts_with("Codex skills:"))
        .expect("Codex startup must explain how to invoke the finish skill");
    assert!(hint.contains("`$finish`"), "{hint}");
    assert!(hint.contains("say `finish`"), "{hint}");
    assert!(!hint.contains("/finish"), "{hint}");
    let agents = crate::store::open_agent_store(&cas_root).expect("agent store");
    let ids: Vec<String> = agents
        .list(None)
        .expect("agents")
        .into_iter()
        .map(|a| a.id)
        .collect();
    assert_eq!(
        ids,
        ["codex-true-leopard-45-registered"],
        "no ghost row under the thread id"
    );
}
