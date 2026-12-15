//! MCP tests from `crates/cas-mcp-server/src/tools/service/qa_pass_ops.rs` that need the `cas` application.

use crate::mcp::tools::service::CasService;
use crate::qa_pass::PreExistingIssue;
use cas_types::QaPass;

#[test]
fn matched_comment_error_does_not_file_duplicate_cas_47f7() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    // The project tracker, and a gh that lists a matching open issue but
    // refuses the evidence comment: the real matcher, comment and filer.
    let mut config = crate::config::Config::load(&root).unwrap();
    config.set("issues.repo", "example/repo").unwrap();
    config.save(&root).unwrap();
    let gh = dir.path().join("gh-fixture");
    crate::test_paths::warm_stub(
        &gh,
        "#!/bin/sh\ncase \"$1 $2\" in\n  'issue list') printf '%s\\n' '[{\"url\":\"https://github.com/example/repo/issues/7\",\"title\":\"t\",\"body\":\"HTTP_503_FIXTURE: matched issue comment failed\"}]' ;;\n  'issue comment') echo 'HTTP_503_FIXTURE: comment refused' >&2; exit 1 ;;\n  *) exit 1 ;;\nesac\n",
    );
    env.set(crate::github_issue_attach::GH_BIN_ENV, gh);
    let store = crate::store::open_task_store(&root).unwrap();
    store.init().unwrap();
    let delivery = cas_types::Task::new("cas-delivery".into(), "Delivery".into());
    store.create_atomic(&delivery, &[], None, None).unwrap();
    let service = CasService::new(crate::mcp::CasCore::with_daemon(root, None, None),
        #[cfg(feature = "mcp-proxy")] None);
    let now = chrono::Utc::now();
    let pass = QaPass {
        id: "qapass-fixture".into(), task_id: delivery.id.clone(), round: 1,
        implementer_agent_id: "implementer".into(), branch: "factory/fixture".into(),
        bound_head: "fixture-head".into(), qa_task_id: None, reviewer_agent_id: None,
        state: cas_types::QaPassState::Passed, summary: None, issues_json: None,
        ledger_path: None, issuer_agent_id: None, requested_at: now, deadline_at: now, resolved_at: None,
    };
    let issue = PreExistingIssue {
        id: "F1".into(), problem: "Existing fixture failure".into(),
        repro: "HTTP_503_FIXTURE: matched issue comment failed".into(),
        affected: "Fixture caller".into(), ..Default::default()
    };
    let failure = "HTTP_503_FIXTURE";
    let output = service.file_pre_existing_follow_ups(&delivery.id, &pass, &[issue.clone()], "LEDGER.md");
    assert_eq!(store.list(None).unwrap().len(), 1, "a failed comment must not file a duplicate task: {output}");
    assert!(output.contains(failure), "dependency failure code must survive: {output}");
    service.file_pre_existing_follow_ups_with_matcher(&delivery.id, &pass, &[issue.clone()], "LEDGER.md",
        |_| Ok(Some("https://github.com/example/repo/issues/7".into())));
    assert_eq!(store.list(None).unwrap().len(), 1);
    service.file_pre_existing_follow_ups_with_matcher(&delivery.id, &pass, &[issue], "LEDGER.md", |_| Ok(None));
    let tasks = store.list(None).unwrap();
    assert_eq!(tasks.len(), 2);
    let follow_up = tasks.iter().find(|task| task.id != delivery.id).unwrap();
    assert!(store.get_dependencies(&follow_up.id).unwrap().iter().any(|dep| dep.to_id == delivery.id));
}
