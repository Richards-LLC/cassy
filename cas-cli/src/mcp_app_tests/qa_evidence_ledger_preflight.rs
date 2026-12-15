//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/qa_evidence_gate.rs` that need the `cas` application.

use cas_types::Task;

use crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::ledger_preflight;

#[test]
fn ledger_preflight_preserves_batch_evidence_ownership() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    env.set_current_dir(dir.path());
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let artifacts = dir.path().join("artifacts");
    let mut config = crate::config::Config::default();
    config
        .set("factory.artifacts_root", artifacts.to_str().unwrap())
        .unwrap();
    let mut task = Task::new("cas-ledger-batch".into(), "Batch delivery".into());
    task.demo_statement = "Walk the assembled staging build".into();
    for (mode, allowed_missing) in [("batch", true), ("per_task", false)] {
        config.set("qa.mode", mode).unwrap();
        config.save(&root).unwrap();
        assert_eq!(
            ledger_preflight(&root, &task, true).is_ok(),
            allowed_missing,
            "{mode}: shared batch evidence must not become a missing individual ledger"
        );
    }
    config.set("qa.mode", "batch").unwrap();
    config.save(&root).unwrap();
    let task_dir =
        crate::config::project_factory_artifacts_root(&root, &artifacts).join(&task.id);
    std::fs::create_dir_all(&task_dir).unwrap();
    std::fs::write(task_dir.join("LEDGER.md"), "malformed evidence").unwrap();
    let _ = ledger_preflight(&root, &task, true)
            .unwrap_err();
    let ledger = task_dir.join("LEDGER.md");
    for (owner, covers, accepted) in [
        (task.id.as_str(), Vec::new(), true),
        ("cas-other", Vec::new(), false),
        ("cas-other", vec![task.id.clone()], true),
    ] {
        let mut author = task.clone();
        author.id = owner.into();
        let body = crate::qa_ledger::scaffold_with_coverage(&author, &[], "fixture-build", &covers)
            .replacen(&format!("# QA evidence: {owner}"), &format!("# QA evidence: {owner} — frozen sign-in release review"), 1);
        std::fs::write(&ledger, body).unwrap();
        let cli_check = crate::mcp::host::task_tests::check_qa_ledger(&ledger, &task);
        assert_eq!(cli_check.ok, accepted, "CLI {owner}");
        assert_eq!(ledger_preflight(&root, &task, true).is_ok(), accepted, "close {owner}");
    }
}
