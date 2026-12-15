//! QA evidence paths agreed between the PreToolUse hook and the close gate
//! (GH #1061), moved from `cas_factory_ops::qa_evidence` because they drive the
//! application's hook handler and close service.

use std::path::{Path, PathBuf};

use crate::ops::qa_workflow_hooks::test_hooks::QaTestHooks;
use crate::qa_ledger::Application;

// Both crates' tests share this fixture; these tests use only part of it.
#[allow(dead_code)]
#[path = "../../../crates/cas-factory-ops/src/qa_evidence/test_fixture.rs"]
mod fixture;
use fixture::*;
// The shared fixture (another crate's file) touches no process state. Its own
// name keeps the test-env lint from resolving `Fixture::new` to this crate's
// unrelated fixtures, which take a guard themselves.
type QaEvidenceFixture = Fixture;

fn scoped_factory_fixture() -> (Fixture, PathBuf, PathBuf) {
    let mut fx = QaEvidenceFixture::new();
    let cas_root = fx.repo.join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let base = fx.task_dir.parent().unwrap().to_path_buf();
    // GH #2111: omitted mode resolves to batch and defers individual bundles.
    // These GH #1061 controls exercise per-task bundle paths and validation.
    std::fs::write(cas_root.join("config.toml"), format!(
        "[factory]\nartifacts_root = {:?}\n[qa]\nmode = 'per_task'\nuser_facing_paths = [\"web/**\"]\n",
        base.display().to_string()
    )).unwrap();
    let [scoped, legacy] = crate::config::factory_task_artifact_dirs(&cas_root, &base, TASK);
    std::fs::remove_dir(&fx.task_dir).unwrap();
    fx.task_dir = scoped.clone();
    (fx, cas_root, legacy)
}

fn hook_bundle_write(fx: &Fixture, cas_root: &Path, bundle: &Path) -> serde_json::Value {
    let input = cas_core::hooks::types::HookInput {
        session_id: "qa-path-contract".into(),
        cwd: fx.repo.display().to_string(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some("Write".into()),
        tool_input: Some(serde_json::json!({"file_path": bundle, "content": "bundle"})),
        ..Default::default()
    };
    Application.pre_tool_use(cas_root, &input)
}

fn integrated_scoped_close(fx: &Fixture, cas_root: &Path, notes: &str) -> Result<Vec<String>, String> {
    let mut task = crate::types::Task::new(TASK.into(), "QA path agreement".into());
    task.notes = notes.into();
    Application.evidence_notes(cas_root, &task, &fx.repo, &fx.head, &["web/app.css".into()])
}

/// GH #1061: a long-running close service can retain a flat-path citation
/// after PreToolUse has switched new writes to the project namespace.
#[test]
fn scoped_hook_bundle_satisfies_close_with_either_citation_gh_1061() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    let (fx, cas_root, legacy) = scoped_factory_fixture();
    let bundle = fx.task_dir.join("qa/bundle.json");
    let decision = hook_bundle_write(&fx, &cas_root, &bundle);
    assert_eq!(decision["permissionDecision"], "allow", "{decision}");
    fx.write_bundle(|_| {});
    assert!(!legacy.exists(), "no flat directory exists in the reported incident");
    for legacy_directory_exists in [false, true] {
        if legacy_directory_exists {
            std::fs::create_dir_all(&legacy).unwrap();
            std::fs::write(legacy.join("LEDGER.md"), "historical ledger").unwrap();
        }
        for citation in [bundle.clone(), legacy.join("qa/bundle.json")] {
            let notes = integrated_scoped_close(&fx, &cas_root, &format!("qa-bundle: {}", citation.display()))
                .unwrap_or_else(|error| panic!("citation {}: {error}", citation.display()));
            assert!(notes.iter().any(|note| note.contains(bundle.to_str().unwrap())), "{notes:?}");
        }
    }
}

#[test]
fn missing_bundle_refusal_requests_hook_writable_path_gh_1061() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    let (fx, cas_root, legacy) = scoped_factory_fixture();
    let bundle = fx.task_dir.join("qa/bundle.json");
    for notes in [String::new(), format!("qa-bundle: {}", legacy.join("qa/bundle.json").display())] {
        let error = integrated_scoped_close(&fx, &cas_root, &notes).unwrap_err();
        // The recommended command's argument is the only `notes="qa-bundle: <path>"` it prints.
        let cited: Vec<&str> = error
            .split(&format!("notes=\"{} ", crate::qa_evidence::BUNDLE_CITATION))
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .collect();
        assert!(cited.contains(&bundle.to_str().unwrap()), "{error}");
        assert!(cited.iter().all(|path| !path.contains(legacy.to_str().unwrap())), "{error}");
        assert_eq!(hook_bundle_write(&fx, &cas_root, &bundle)["permissionDecision"], "allow");
    }
    let denied = hook_bundle_write(&fx, &cas_root, &legacy.join("qa/bundle.json"));
    assert_eq!(denied["permissionDecision"], "deny", "{denied}");
    assert!(denied["permissionDecisionReason"].as_str().unwrap()
        .contains(fx.task_dir.parent().unwrap().to_str().unwrap()), "{denied}");
}

#[test]
fn citation_migration_preserves_validation_boundaries_gh_1061() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "worker");
    let (fx, cas_root, legacy) = scoped_factory_fixture();
    let bundle = fx.write_bundle(|_| {});
    let historical = legacy.join("qa/bundle.json");
    std::fs::create_dir_all(historical.parent().unwrap()).unwrap();
    std::fs::write(&historical, "invalid historical manifest").unwrap();
    let error = integrated_scoped_close(&fx, &cas_root, &format!("qa-bundle: {}", historical.display())).unwrap_err();
    assert!(error.contains(historical.to_str().unwrap()), "{error}");

    assert_eq!(hook_bundle_write(&fx, &cas_root, &bundle)["permissionDecision"], "allow");

    // A valid bundle elsewhere cannot be substituted for a cited task file.
    let unrelated = legacy.parent().unwrap().join("other-project/qa/bundle.json");
    std::fs::create_dir_all(unrelated.parent().unwrap()).unwrap();
    std::fs::copy(&bundle, &unrelated).unwrap();
    for citation in [unrelated.clone(), legacy.join("../other-project/qa/bundle.json")] {
        let error = integrated_scoped_close(&fx, &cas_root, &format!("qa-bundle: {}", citation.display())).unwrap_err();
    }
    // Remapping still enforces the delivered commit, rather than trusting the
    // presence of a scoped manifest alone.
    std::fs::remove_file(&historical).unwrap();
    fx.write_bundle(|manifest| manifest["head_sha"] = serde_json::json!("0".repeat(40)));
    let error = integrated_scoped_close(&fx, &cas_root, &format!("qa-bundle: {}", historical.display())).unwrap_err();

    #[cfg(unix)]
    {
        std::fs::remove_file(&bundle).unwrap();
        std::os::unix::fs::symlink(&unrelated, &bundle).unwrap();
        let error = integrated_scoped_close(&fx, &cas_root, &format!("qa-bundle: {}", historical.display())).unwrap_err();

        // A dangling historical symlink is an existing unsafe citation,
        // never permission to switch to a different bundle.
        std::os::unix::fs::symlink(legacy.join("absent.json"), &historical).unwrap();
        let error = integrated_scoped_close(&fx, &cas_root, &format!("qa-bundle: {}", historical.display())).unwrap_err();
    }
}
