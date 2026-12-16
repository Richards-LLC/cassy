//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/related_recall_response_tests.rs` that need the `cas` application.
//!
//! Response-level regression coverage for GH #257. Recall must be useful at
//! the decision point, but a project with no prior context must receive the
//! exact legacy create receipt rather than a permanent empty heading.
use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::{
    DUPLICATE_TITLE_SIMILARITY_THRESHOLD, RELATED_RECALL_CHAR_CAP, RELATED_RECALL_LIMIT,
    task_recall_query, title_similarity, worker_start_target_base,
};
use crate::mcp::tools::types::{DependencyRequest, IdRequest, SearchRequest, TaskCreateRequest};
use crate::test_env_guard::TestEnvGuard;
use crate::worktree::GitOperations;
use cas_types::{Dependency, DependencyType, Entry, Task, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ErrorCode};
use tempfile::TempDir;

fn text(result: CallToolResult) -> String {
    result
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn duplicate_title_similarity_flags_near_identical_titles_but_not_unrelated_work() {
    assert!(
        title_similarity(
            "Guard concurrent supervisors against planning race",
            "Guard concurrent supervisors against planning race conditions",
        ) >= DUPLICATE_TITLE_SIMILARITY_THRESHOLD
    );
    assert!(
        title_similarity(
            "Guard concurrent supervisors against planning race",
            "Add release note Slack publication receipts",
        ) < DUPLICATE_TITLE_SIMILARITY_THRESHOLD
    );
    assert_eq!(title_similarity("Task A", "Task B"), 0.0);
    assert_eq!(
        title_similarity(
            "Task A — no-dep-found error regression",
            "Task B — no-dep-found error regression",
        ),
        0.0
    );
}

/// cas-60e3 (GH #1006 item 2): a child created under an epic repeats the
/// epic's identifiers; the epic is not its duplicate. A near-identical
/// sibling still shows up, but only as a warning on the receipt. A
/// matching task outside the epic still requires confirmation.
#[tokio::test]
async fn duplicate_check_skips_the_parent_epic_and_only_warns_on_siblings() {
    let temp = TempDir::new().expect("temporary project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let identifiers = "Migrate refund readers in payments.service.ts:412 and \
                           refunds.controller.ts:88 to read paymentIntentId from the payments table";

    // Seed the epic straight into the store: a factory epic create needs
    // a resolvable agent identity for epic_verification_owner, and this
    // test is about the child's duplicate check, not epic creation.
    let store = core.open_task_store().expect("task store");
    store.init().expect("initialize task store");
    let mut epic = Task::new(
        "cas-60e3-epic".into(),
        "Payments SOW: refund readers read the payments table".into(),
    );
    epic.task_type = TaskType::Epic;
    epic.description = identifiers.to_string();
    store.add(&epic).expect("add epic");
    let epic_id = epic.id.clone();

    let mut first = child_request(
        "E1.8 refund readers read the payments table",
        epic_id.clone(),
    );
    first.description = Some(identifiers.to_string());
    let created = core
        .cas_task_create(Parameters(first))
        .await
        .expect("a child that repeats its epic's identifiers is not a duplicate of the epic");
    let text = format!("{:?}", created.content);
    assert!(!text.contains("SIBLING OVERLAP"), "{text}");
    let first_id = core
        .open_task_store()
        .expect("task store")
        .list(None)
        .expect("list tasks")
        .into_iter()
        .find(|task| task.title.starts_with("E1.8"))
        .expect("first child")
        .id;

    let mut second = child_request(
        "E1.9 refund readers read the payments table",
        epic_id.clone(),
    );
    second.description = Some(identifiers.to_string());
    let created = core
        .cas_task_create(Parameters(second))
        .await
        .expect("a sibling overlap never blocks creation");
    let text = format!("{:?}", created.content);
    assert!(
        text.contains("SIBLING OVERLAP") && text.contains(&first_id),
        "the sibling overlap is reported on the receipt: {text}"
    );
    assert!(
        !text.contains(&epic_id),
        "the parent epic is never named: {text}"
    );

    let outside = core
        .cas_task_create(Parameters(described_task_request(
            "E1.10 refund readers read the payments table",
            identifiers,
        )))
        .await
        .expect_err("a matching task outside the epic still needs confirmation");
}

#[tokio::test]
async fn peer_created_task_searches_by_id_and_blocks_identical_sibling_recreation() {
    let temp = TempDir::new().expect("temporary project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let store = core.open_task_store().expect("task store");
    store.init().expect("initialize task store");

    let mut epic = Task::new("cas-ep16".into(), "Search freshness epic".into());
    epic.task_type = TaskType::Epic;
    store.add(&epic).expect("add epic");
    let peer_task = Task::new(
        "cas-1668".into(),
        "Quasar marigold dependency reconciliation".into(),
    );
    store
        .create_atomic(
            &peer_task,
            &[],
            Some(&epic.id),
            None,
        )
        .expect("persist peer-created task and parent edge");

    let id_results = core
        .cas_search(Parameters(SearchRequest {
            query: peer_task.id.clone(),
            limit: 10,
            doc_type: Some("task".to_string()),
            scope: "all".to_string(),
            tags: None,
        }))
        .await
        .expect("search by canonical task ID");
    let id_results = text(id_results);
    assert!(id_results.contains(&peer_task.id), "{id_results}");

    let semantic_results = core
        .cas_search(Parameters(SearchRequest {
            query: "quasar marigold dependency".to_string(),
            limit: 10,
            doc_type: Some("task".to_string()),
            scope: "all".to_string(),
            tags: None,
        }))
        .await
        .expect("search peer-created task by content");
    let semantic_results = text(semantic_results);
    assert!(semantic_results.contains(&peer_task.id), "{semantic_results}");

    let mut changed_task = peer_task.clone();
    changed_task.title.push_str(" updated");
    store.update(&changed_task).expect("update one canonical task");
    let search_index = core.open_search_index().expect("search index");
    let refreshed = search_index
        .refresh_tasks(&store.list(None).expect("list tasks after update"))
        .expect("refresh changed task");
    assert_eq!(refreshed, 1, "only the updated task document is rewritten");

    let before = store.list(None).expect("list tasks before duplicate").len();
    let mut duplicate = child_request(&changed_task.title, epic.id.clone());
    duplicate.description = Some(changed_task.description.clone());
    let error = core
        .cas_task_create(Parameters(duplicate))
        .await
        .expect_err("identical sibling work must offer reuse before writing");
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert!(error.message.contains(&peer_task.id), "{}", error.message);
    assert_eq!(
        store.list(None).expect("list tasks after duplicate").len(),
        before
    );
}

#[tokio::test]
async fn sibling_safety_block_does_not_hide_distinct_scope_cas_8bcb() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_SESSION_ID", "boilerplate-planner");
    std::fs::create_dir_all(env.home().join("project")).unwrap();
    let core = CasCore::with_daemon(env.home().join("project"), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let mut epic = Task::new("cas-safety-epic".into(), "QA journeys".into());
    epic.task_type = TaskType::Epic;
    store.add(&epic).unwrap();
    let safety = "SAFETY: never read backend .env; stub /api/ and abort production hosts.\n\
                      BUILD: NUXT_SSR=false; use 200.html and tests/auth.setup.ts.\n\
                      DELIVER: ledger rows PASS or FAIL; all HARD assertions apply.";
    for (title, scope) in [
        ("Walk checkout", "Verify checkout-payment on /checkout in pages/checkout.vue."),
        ("Walk account", "Verify account-profile on /account in pages/account.vue."),
        ("Walk search", "Verify search-results on /search in pages/search.vue."),
    ] {
        let mut request = child_request(title, epic.id.clone());
        request.description = Some(format!("{scope}\n\n{safety}"));
        let receipt = text(core.cas_task_create(Parameters(request)).await.unwrap());
        assert!(!receipt.contains("SIBLING OVERLAP"), "{title}: {receipt}");
    }
    let mut duplicate = child_request("Inspect payment journey", epic.id.clone());
    duplicate.description = Some(format!(
        "Check checkout-payment on /checkout in pages/checkout.vue for a completed order.\n\n{safety}"
    ));
    let receipt = text(core.cas_task_create(Parameters(duplicate)).await.unwrap());
    assert!(receipt.contains("SIBLING OVERLAP"), "genuine scope overlap: {receipt}");
    assert!(receipt.contains("pages/checkout.vue"), "{receipt}");
    assert!(!receipt.contains("overlapping identifiers: .env"), "{receipt}");

    // Shared scope in just a pair is not epic-wide boilerplate, even
    // when the two briefs also repeat the real safety block.
    let settlement = "Read ledgerStore in src/ledger.ts.\nRepair settlementReader in src/settlement.ts.";
    for (title, scope, should_warn) in [
        ("Inspect settlement storage", "Unique extraction scope.", false),
        ("Repair settlement history", "Unique history scope.", true),
    ] {
        let mut request = child_request(title, epic.id.clone());
        request.description = Some(format!("{scope}\n\n{settlement}\n\n{safety}"));
        let receipt = text(core.cas_task_create(Parameters(request)).await.unwrap());
        assert_eq!(receipt.contains("SIBLING OVERLAP"), should_warn, "{title}: {receipt}");
        if should_warn {
            assert!(receipt.contains("ledgerStore"), "pair-only scope stays visible: {receipt}");
        }
    }
}

#[tokio::test]
async fn generic_identifier_overlap_does_not_warn_cas_b8ad() {
    let mut env = TestEnvGuard::temp_home();
    for key in ["CAS_FACTORY_MODE", "CAS_FACTORY_SESSION", "CAS_AGENT_ROLE", "CAS_AGENT_ID",
        "CAS_AGENT_NAME", "CAS_ROOT", "CAS_CLONE_PATH", "CAS_SESSION_ID"] {
        env.remove(key);
    }
    let temp = TempDir::new().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    core.cas_task_create(Parameters(described_task_request(
        "Publish batch one release notes",
        "Do NOT repeat before/after report. Describe payment chargeback rollout with ledger audit.",
    ))).await.unwrap();
    core.cas_task_create(Parameters(described_task_request(
        "Publish batch two release notes",
        "Do NOT repeat before/after report. Describe search ranking rollout with cursor query.",
    ))).await.expect("NOT and before/after are generic prose, not shared identifiers");
}

#[tokio::test]
async fn generic_only_title_overlap_requires_near_identity_cas_b8ad() {
    let mut env = TestEnvGuard::temp_home();
    for key in ["CAS_FACTORY_MODE", "CAS_FACTORY_SESSION", "CAS_AGENT_ROLE", "CAS_AGENT_ID",
        "CAS_AGENT_NAME", "CAS_ROOT", "CAS_CLONE_PATH", "CAS_SESSION_ID"] {
        env.remove(key);
    }
    let temp = TempDir::new().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    core.cas_task_create(Parameters(plain_task_request("Publish release notes report"))).await.unwrap();
    core.cas_task_create(Parameters(plain_task_request("Publish release notes report before")))
        .await.expect("generic-only title overlap needs a higher threshold");
    let warning = core.cas_task_create(Parameters(plain_task_request("Publish release notes report")))
        .await.expect_err("an exact duplicate title still warns");
}

#[tokio::test]
async fn duplicate_description_warning_flags_the_gh679_pair() {
    let temp = TempDir::new().expect("temporary project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let first_title = "Backend: workspaces are still created container-less on 3 phone-based paths, and 3 divergent \"ensure default container\" seams exist ('ideas' / 'Inbox' / SMS-import)";
    let first_description = "The ensureDefaultProjects function remains divergent at phone-workspace.service.ts:158/687/1031. The 'ideas', 'Inbox', and SMS-import seams all need the same backfill.";
    let second_title = "Backend: wire ensureDefaultProjects into the three phone-based workspace creation paths + unify the three divergent default-container seams";
    let second_description = "Wire ensureDefaultProjects into phone-workspace.service.ts:158/687/1031, unifying the 'ideas', 'Inbox', and SMS-import seams and applying the same backfill.";

    core.cas_task_create(Parameters(described_task_request(
        first_title,
        first_description,
    )))
    .await
    .expect("the original GH #679 task should be created");
    let original_id = core
        .open_task_store()
        .expect("task store")
        .list(None)
        .expect("list tasks")
        .into_iter()
        .find(|task| task.title == first_title)
        .expect("original GH #679 task")
        .id;

    let warning = core
        .cas_task_create(Parameters(described_task_request(
            second_title,
            second_description,
        )))
        .await
        .expect_err("the GH #679 twin must require confirmation");
    assert_eq!(warning.code, ErrorCode::INVALID_PARAMS);
    assert!(warning.message.contains(&original_id), "{}", warning.message);
    for identifier in [
        "ensuredefaultprojects",
        "phone-workspace.service.ts:158",
        "phone-workspace.service.ts:687",
        "phone-workspace.service.ts:1031",
        "ideas",
        "inbox",
        "sms-import",
    ] {
        assert!(
            warning.message.to_ascii_lowercase().contains(identifier),
            "warning must name overlapping identifier {identifier:?}: {}",
            warning.message
        );
    }
}

#[tokio::test]
async fn generic_description_overlap_does_not_warn_for_distinct_tasks() {
    let temp = TempDir::new().expect("temporary project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let pairs = [
        (
            (
                "Backend: improve workspace creation metrics",
                "Update backend service behavior and add tests for the workspace workflow.",
            ),
            (
                "Backend: improve workspace deletion metrics",
                "Update backend service behavior and add tests for the account workflow.",
            ),
        ),
        (
            (
                "Add task lifecycle logging",
                "Review the service changes and update the integration tests for the release.",
            ),
            (
                "Remove task lifecycle logging",
                "Review the service changes and update the unit tests for the release.",
            ),
        ),
        (
            (
                "Handle API timeout errors",
                "Improve error handling in the client and document the expected behavior.",
            ),
            (
                "Handle API retry errors",
                "Improve error handling in the server and document the expected behavior.",
            ),
        ),
    ];

    for ((first_title, first_description), (second_title, second_description)) in pairs {
        core.cas_task_create(Parameters(described_task_request(
            first_title,
            first_description,
        )))
        .await
        .expect("distinct first task should be created");
        core.cas_task_create(Parameters(described_task_request(
            second_title,
            second_description,
        )))
        .await
        .unwrap_or_else(|error| {
            panic!("generic overlap must not warn for distinct task {second_title:?}: {error}")
        });
    }
}

#[tokio::test]
async fn duplicate_title_warning_keeps_short_distinguishing_tokens() {
    let temp = TempDir::new().expect("temp project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);

    for (first, second) in [("Task A", "Task B"), ("List task 0", "List task 1")] {
        core.cas_task_create(Parameters(plain_task_request(first)))
            .await
            .unwrap_or_else(|error| panic!("{first:?} should create: {error}"));
        core.cas_task_create(Parameters(plain_task_request(second)))
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "{second:?} must not trigger a duplicate warning after {first:?}: {error}"
                )
            });
    }
}

fn epic_request(title: &str, description: &str) -> TaskCreateRequest {
    TaskCreateRequest {
        title: title.to_string(),
        description: Some(description.to_string()),
        priority: 2,
        task_type: "epic".to_string(),
        risk: Some("none".to_string()),
        door: None,
        review_dispatch_id: None,
        proof_targets: None,
        supervisor_override: None,
        reason: None,
        labels: None,
        notes: None,
        blocked_by: None,
        design: None,
        acceptance_criteria: None,
        external_ref: None,
        assignee: None,
        demo_statement: None,
        execution_note: None,
        epic: None,
        depth: None,
    }
}

fn child_request(title: &str, epic: String) -> TaskCreateRequest {
    TaskCreateRequest {
        title: title.to_string(),
        description: Some("A child planned under the test epic.".to_string()),
        priority: 2,
        task_type: "task".to_string(),
        risk: Some("none".to_string()),
        door: None,
        review_dispatch_id: None,
        proof_targets: None,
        supervisor_override: None,
        reason: None,
        labels: None,
        notes: None,
        blocked_by: None,
        design: None,
        acceptance_criteria: None,
        external_ref: None,
        assignee: None,
        demo_statement: None,
        execution_note: None,
        epic: Some(epic),
        depth: None,
    }
}

fn plain_task_request(title: &str) -> TaskCreateRequest {
    TaskCreateRequest {
        title: title.to_string(),
        description: None,
        priority: 2,
        task_type: "task".to_string(),
        risk: Some("none".to_string()),
        door: None,
        review_dispatch_id: None,
        proof_targets: None,
        supervisor_override: None,
        reason: None,
        labels: None,
        notes: None,
        blocked_by: None,
        design: None,
        acceptance_criteria: None,
        external_ref: None,
        assignee: None,
        demo_statement: None,
        execution_note: None,
        epic: None,
        depth: None,
    }
}

#[tokio::test]
async fn create_path_leaves_risk_and_proof_targets_optional_without_an_advisory() {
    let _env = TestEnvGuard::temp_home();
    let temp = TempDir::new().expect("temporary project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    for risk in [None, Some("blast-radius")] {
        let mut request = plain_task_request(if risk.is_none() { "Repair gear rotation" } else { "Index document storage" });
        request.risk = risk.map(str::to_owned);
        core.cas_task_create(Parameters(request)).await.unwrap();
    }
    let tasks = core.open_task_store().unwrap().list(None).unwrap();
    assert_eq!(tasks.len(), 2);
    assert!(tasks.iter().all(|task| task.proof_targets.is_empty()));
    assert!(tasks.iter().any(|task| task.risk.is_empty()));
    assert!(tasks.iter().any(|task| task.risk == [cas_types::TaskRisk::BlastRadius]));
    assert!(tasks.iter().all(|task| crate::gates::codes_in(&task.notes).is_empty()));
}

#[tokio::test]
async fn task_mutations_warn_only_when_acceptance_proof_needs_a_later_stage() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_SESSION_ID", "acceptance-proof-timing-test");
    let temp = TempDir::new().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    let delayed = "Before merging, require a one-hour post-deploy measurement of p95 latency.";
    let observable = "Collect p95 latency after deployment to staging. \
                          Measure production latency after deployment as a follow-up.";
    let assert_advisory = |result: CallToolResult, expected| {
        assert_ne!(result.is_error, Some(true));
        let response = text(result);
        assert_eq!(
            crate::gates::codes_in(&response).contains(&"N-108"),
            expected,
            "{response}"
        );
    };

    for (title, initial, replacement, warns_on_create) in [
        ("Measure checkout latency", delayed, observable, true),
        ("Check search performance", observable, delayed, false),
    ] {
        let mut request = plain_task_request(title);
        request.acceptance_criteria = Some(initial.into());
        assert_advisory(
            core.cas_task_create(Parameters(request)).await.unwrap(),
            warns_on_create,
        );
        let id = store.list(None).unwrap().into_iter().find(|task| task.title == title).unwrap().id;

        let request = serde_json::from_value(serde_json::json!({
            "id": id, "acceptance_criteria": replacement,
        })).unwrap();
        assert_advisory(
            core.cas_task_update(Parameters(request)).await.unwrap(),
            !warns_on_create,
        );
        assert_advisory(
            core.cas_task_start(Parameters(IdRequest { id: id.clone() })).await.unwrap(),
            !warns_on_create,
        );

        let saved = store.get(&id).unwrap();
        assert_eq!(saved.acceptance_criteria, replacement);
        assert_eq!(saved.status, TaskStatus::InProgress);
        assert_eq!(crate::gates::codes_in(&saved.notes).contains(&"N-108"), !warns_on_create);
    }
}


#[tokio::test]
async fn platform_risk_without_title_prefix_warns_on_create_and_update_gh_2314() {
    let _env = TestEnvGuard::temp_home();
    let temp = TempDir::new().expect("temporary project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let warning = crate::factory_build_routing::platform_prefix_warning(
        "Repair gear rotation", &[cas_types::TaskRisk::Platform],
    ).expect("an unprefixed platform-risk title warns");
    let create = |title: &str| {
        let mut request = plain_task_request(title);
        request.risk = Some("platform".to_string());
        request
    };
    let bare = text(core.cas_task_create(Parameters(create("Repair gear rotation"))).await.unwrap());
    assert!(bare.contains(&warning), "{bare}");
    let pinned = text(core.cas_task_create(Parameters(create("Linux: swap spindle bearings"))).await.unwrap());
    assert!(!pinned.contains(&warning), "{pinned}");

    let id = core.open_task_store().unwrap().list(None).unwrap().into_iter()
        .find(|task| task.title == "Linux: swap spindle bearings").unwrap().id;
    for (fields, warns) in [
        (serde_json::json!({"title": "Calibrate lens focus"}), true),
        (serde_json::json!({"title": "macOS: swap spindle bearings"}), false),
    ] {
        let mut fields = fields;
        fields["id"] = serde_json::json!(id);
        let request: crate::mcp::tools::types::TaskUpdateRequest = serde_json::from_value(fields).unwrap();
        let updated = text(core.cas_task_update(Parameters(request)).await.unwrap());
        assert_eq!(updated.contains(&warning), warns, "{updated}");
    }
}

#[tokio::test]
async fn standalone_create_targets_main_without_creating_a_train() {
    let _env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let temp = TempDir::new().unwrap();
    let repo = temp.path();
    for args in [vec!["init", "-q", "-b", "main"], vec!["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "--allow-empty", "-qm", "base"], vec!["remote", "add", "origin", "https://github.com/example/target-test.git"]] {
        assert!(crate::bounded_process::Command::new("git").current_dir(repo).args(args).status().unwrap().success());
    }
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(root.join("config.toml"), "[factory]\nrelease_train = true\n").unwrap();
    let core = CasCore::with_daemon(root, None, None);
    let response = core.cas_task_create(Parameters(plain_task_request("Repair gear bearings"))).await.unwrap();
    let store = core.open_task_store().unwrap();
    let tasks = store.list(None).unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].deliverables.work_target.as_ref().map(|target| target.target_branch.as_str()), Some("main"), "{response:?}");
    assert!(store.get_parent_epic(&tasks[0].id).unwrap().is_none());
    assert!(tasks.iter().all(|task| task.task_type != TaskType::Epic));
}

#[tokio::test]
async fn standalone_create_in_fresh_git_init_warns_without_blocking() {
    let temp = TempDir::new().expect("temporary project");
    let repo = temp.path();
    assert!(
        crate::bounded_process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(repo)
            .status()
            .unwrap()
            .success()
    );
    let core = CasCore::with_daemon(repo.to_path_buf(), None, None);
    let receipt = text(
        core.cas_task_create(Parameters(plain_task_request("Fresh project task")))
            .await
            .expect("missing commit and origin must not block task creation"),
    );
    assert!(receipt.contains("WORK TARGET UNRESOLVED"), "{receipt}");
    assert!(receipt.contains("epic_base_branch"), "{receipt}");
    assert!(receipt.contains("target_branch"), "{receipt}");
    let task = core
        .open_task_store()
        .unwrap()
        .list(None)
        .unwrap()
        .pop()
        .expect("task persisted");
    assert!(task.deliverables.work_target.is_none());

    std::fs::create_dir_all(repo.join(".cas")).unwrap();
    std::fs::write(
        repo.join(".cas/config.toml"),
        "[factory]\nepic_base_branch = \"bad..branch\"\n",
    )
    .unwrap();
    assert!(
        crate::bounded_process::Command::new("git")
            .args([
                "remote",
                "add",
                "origin",
                "https://github.com/example/fresh-project.git",
            ])
            .current_dir(repo)
            .status()
            .unwrap()
            .success()
    );
    let invalid_target_receipt = text(
        core.cas_task_create(Parameters(plain_task_request("Invalid target task")))
            .await
            .expect("invalid configured target must not block task creation"),
    );
    assert!(
        invalid_target_receipt.contains("WORK TARGET UNRESOLVED")
            && invalid_target_receipt.contains("target_branch"),
        "{invalid_target_receipt}"
    );
    let invalid_target_task = core
        .open_task_store()
        .unwrap()
        .list(None)
        .unwrap()
        .into_iter()
        .find(|task| task.title == "Invalid target task")
        .expect("task persisted despite invalid target");
    assert!(invalid_target_task.deliverables.work_target.is_none());
}

/// GH #2507: only a factory task that names no mode, in a repository with
/// no `origin`, leaves the `push_branch` default.
#[tokio::test]
async fn remote_less_factory_task_defaults_to_local_merge_gh_2507() {
    use cas_types::DeliveryMode::{LocalMerge, PushBranch};

    let mut env = TestEnvGuard::temp_home();
    for key in ["CAS_FACTORY_SESSION", "CAS_AGENT_ROLE", "CAS_AGENT_ID",
        "CAS_AGENT_NAME", "CAS_ROOT", "CAS_CLONE_PATH", "CAS_SESSION_ID"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    crate::store::known_repos::ensure_host_schema().unwrap();
    let (_temp, repo) = epic_lane_repo();
    let core = CasCore::with_daemon(epic_lane_cas_root(&repo), None, None);
    let store = core.open_task_store().unwrap();
    let mode_of = |title: &str| {
        store.list(None).unwrap().into_iter()
            .find(|task| task.title == title).expect(title).delivery_mode
    };

    core.cas_task_create(Parameters(plain_task_request("Rotate the signing keys")))
        .await.unwrap();
    assert_eq!(mode_of("Rotate the signing keys"), PushBranch, "origin present");

    epic_lane_git(&repo, &["remote", "remove", "origin"]);
    core.cas_task_create(Parameters(plain_task_request("Render invoices as PDF")))
        .await.unwrap();
    assert_eq!(mode_of("Render invoices as PDF"), LocalMerge, "origin absent");

    core.cas_task_create_with_delivery_mode(
        plain_task_request("Tune search ranking"), None, None, false, Some("push_branch"),
    ).await.unwrap();
    assert_eq!(mode_of("Tune search ranking"), PushBranch, "explicit choice kept");

    env.remove("CAS_FACTORY_MODE");
    core.cas_task_create(Parameters(plain_task_request("Archive stale workspaces")))
        .await.unwrap();
    assert_eq!(mode_of("Archive stale workspaces"), PushBranch, "non-factory unchanged");
}

#[tokio::test]
async fn create_supervisor_assignee_skips_worker_staleness_cas_9197() {
    use cas_types::{Agent, AgentRole};

    let mut env = TestEnvGuard::temp_home();
    for key in ["CAS_FACTORY_SESSION", "CAS_AGENT_ROLE", "CAS_AGENT_ID",
        "CAS_AGENT_NAME", "CAS_ROOT", "CAS_CLONE_PATH", "CAS_SESSION_ID"] {
        env.remove(key);
    }
    env.set("CAS_FACTORY_MODE", "1");
    crate::store::known_repos::ensure_host_schema().unwrap();
    let temp = TempDir::new().unwrap();
    let repo = temp.path();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .args(args).current_dir(repo).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("file"), "base").unwrap();
    git(&["add", "file"]);
    git(&["commit", "-qm", "base"]);
    git(&["checkout", "-qb", "epic/fixture"]);
    std::fs::write(repo.join("file"), "epic advance").unwrap();
    git(&["commit", "-qam", "advance"]);
    git(&["checkout", "-q", "main"]);
    let before = git(&["rev-parse", "HEAD"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(root.join("config.toml"),
        "[project]\ncanonical_id=\"github.com/acme/fixture\"\n[factory]\nwarn_stale_assignment=true\nblock_stale_assignment=true\nstale_threshold_commits=1\n").unwrap();
    assert_eq!(crate::mcp::tools::count_unheld_behind(repo, "epic/fixture"), Some(1));
    let core = CasCore::with_daemon(root.clone(), None, None);
    let agents = core.open_agent_store().unwrap();
    let caller = Agent::new_with_role("caller-id".into(), "filing-worker".into(), AgentRole::Worker);
    agents.register(&caller).unwrap();
    core.set_agent_id_for_testing(caller.id);
    // Same checkout and stale target: only the assignee's role differs.
    let tasks = core.open_task_store().unwrap();
    for (role, id, name, title) in [
        (AgentRole::Worker, "worker-id", "stale-worker", "Repair payment reader"),
        (AgentRole::Supervisor, "supervisor-id", "live-supervisor", "Correct invoice totals"),
    ] {
        let mut assignee = Agent::new_with_role(id.into(), name.into(), role);
        assignee.metadata.insert("clone_path".into(), repo.to_string_lossy().into_owned());
        agents.register(&assignee).unwrap();
        // UUID normalization must also survive the supervisor exemption.
        let mut request = plain_task_request(title);
        request.assignee = Some(id.into());
        let result = core.cas_task_create_with_target(
            request, None, Some("epic/fixture"), false,
        ).await;
        if role == AgentRole::Worker {
            let error = result.expect_err("stale worker assignment stays guarded");
            assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
            assert!(tasks.list(None).unwrap().is_empty());
        } else {
            result.expect("supervisor checkout is not a worker lane");
            let saved = tasks.list(None).unwrap();
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].assignee.as_deref(), Some(name));
            assert_eq!(saved[0].deliverables.work_target.as_ref().unwrap().target_branch,
                "epic/fixture");
        }
    }
    assert_eq!(git(&["rev-parse", "HEAD"]), before, "assignment preserves the checkout");
}

// pin: queued dispatch preserves the test policy: worker-owned close and
// the docs-only acceptance-check exception for no-code tasks.
#[tokio::test]
async fn gh1123_create_with_live_assignee_queues_dispatch() {
    let temp = TempDir::new().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let mut worker = cas_types::Agent::new_with_role("worker-id".into(), "assigned-worker".into(), cas_types::AgentRole::Worker);
    worker.factory_session = Some("assignment-session".into());
    worker.metadata.insert("cli".into(), "codex".into());
    core.open_agent_store().unwrap().register(&worker).unwrap();
    let mut request = plain_task_request("Assigned creation dispatch");
    request.assignee = Some(worker.name.clone());
    core.cas_task_create(Parameters(request)).await.unwrap();
    let task = core.open_task_store().unwrap().list(None).unwrap().pop().unwrap();
    let queue = crate::store::open_prompt_queue_store(&core.cas_root).unwrap();
    let rows = queue.peek_for_targets(&[&worker.name], Some("assignment-session"), 10).unwrap();
    assert_eq!(rows.len(), 1, "assigned creation must persist one dispatch without a director tick");
    assert_eq!(rows[0].target, worker.name);
    assert_eq!(rows[0].origin, Some(cas_store::QueueOrigin::Daemon));
    assert!(rows[0].prompt.contains(&format!("action=start id={}", task.id)));
    assert!(rows[0]
        .prompt
        .contains(crate::task_assignment::WORKER_ASSIGNMENT_TEST_POLICY));
    assert!(!rows[0].urgent, "assignment waits for an active tool call to finish");
    // A later director tick shares the producer; it cannot duplicate this dispatch.
    crate::task_assignment::enqueue(&core.cas_root, &task).unwrap();
    assert_eq!(queue.peek_for_targets(&[&worker.name], Some("assignment-session"), 10).unwrap().len(), 1);
    let mut dependent = plain_task_request("Dependent dashboard calibration");
    dependent.assignee = Some(worker.name.clone());
    dependent.blocked_by = Some(task.id.clone());
    let count = core.open_task_store().unwrap().list(None).unwrap().len();
    core.cas_task_create(Parameters(dependent)).await.unwrap_err();
    assert_eq!(core.open_task_store().unwrap().list(None).unwrap().len(), count);
    assert_eq!(queue.peek_for_targets(&[&worker.name], Some("assignment-session"), 10).unwrap().len(), 1);
    let mut config = crate::config::Config::load(&core.cas_root).unwrap();
    let mut orchestration = config.orchestration();
    orchestration.auto_prompt.on_task_assigned = false;
    config.orchestration = Some(orchestration.clone());
    config.save(&core.cas_root).unwrap();
    let mut disabled_worker = cas_types::Agent::new_with_role("disabled-worker-id".into(), "disabled-worker".into(), cas_types::AgentRole::Worker);
    disabled_worker.factory_session = worker.factory_session.clone();
    core.open_agent_store().unwrap().register(&disabled_worker).unwrap();
    let mut disabled = plain_task_request("Disabled dispatch nutrition study");
    disabled.assignee = Some(disabled_worker.id.clone());
    core.cas_task_create(Parameters(disabled)).await.unwrap();
    assert!(queue.peek_for_targets(&[&disabled_worker.name], Some("assignment-session"), 10).unwrap().is_empty());
    orchestration.auto_prompt.on_task_assigned = true;
    config.orchestration = Some(orchestration);
    config.save(&core.cas_root).unwrap();
    let mut next = cas_types::Agent::new_with_role("next-worker-id".into(), "next-worker".into(), cas_types::AgentRole::Worker);
    next.factory_session = worker.factory_session.clone();
    core.open_agent_store().unwrap().register(&next).unwrap();
    let update = serde_json::from_value(serde_json::json!({"id": task.id, "assignee": next.name})).unwrap();
    core.cas_task_update(Parameters(update)).await.unwrap();
    assert_eq!(queue.peek_for_targets(&[&next.name], Some("assignment-session"), 10).unwrap().len(), 1,
        "reassignment must use the same durable producer");
    worker.mark_shutdown();
    core.open_agent_store().unwrap().register(&worker).unwrap();
    let mut retired = plain_task_request("Retired billing workflow");
    retired.assignee = Some(worker.id.clone());
    core.cas_task_create(Parameters(retired)).await.unwrap();
    core.cas_task_create(Parameters(plain_task_request("Unassigned storage cleanup"))).await.unwrap();
    assert_eq!(queue.peek_for_targets(&[&worker.name], Some("assignment-session"), 10).unwrap().len(), 1);

}

#[tokio::test]
async fn create_path_enforces_and_persists_user_facing_demo_statement() {
    let temp = TempDir::new().expect("temporary project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let mut request = plain_task_request("User-facing task gate");
    request.task_type = "feature".to_string();
    request.labels = Some("ui".to_string());

    let error = core
        .cas_task_create(Parameters(request.clone()))
        .await
        .expect_err("user-facing create without demo must be refused");

    assert!(
        core.open_task_store()
            .expect("task store")
            .list(None)
            .expect("list tasks")
            .is_empty(),
        "rejected creation must not leave a task row"
    );

    request.demo_statement = Some("As a reader, I open the page and see the result.".into());
    core.cas_task_create(Parameters(request))
        .await
        .expect("non-empty demo statement should permit creation");
    let task = core
        .open_task_store()
        .expect("task store")
        .list(None)
        .expect("list tasks")
        .pop()
        .expect("created task");
    assert_eq!(
        task.demo_statement,
        "As a reader, I open the page and see the result."
    );
}

fn described_task_request(title: &str, description: &str) -> TaskCreateRequest {
    let mut request = plain_task_request(title);
    request.description = Some(description.to_string());
    request.task_type = "bug".to_string();
    request
}

fn add_memory(core: &CasCore, id: &str, title: &str, content: &str) {
    let mut entry = Entry::new(id.to_string(), content.to_string());
    entry.title = Some(title.to_string());
    let store = core.open_store().expect("open memory store");
    store.add(&entry).expect("add memory");
    core.open_search_index()
        .expect("open search index")
        .index_entry(&entry)
        .expect("index memory");
}

#[tokio::test]
async fn child_create_inherits_the_live_epic_delivery_lane_cas_edba() {
    use cas_types::WorkTarget;

    let temp = TempDir::new().expect("temporary project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let store = core.open_task_store().expect("task store");
    store.init().expect("initialize task store");

    let mut epic = Task::new("cas-edba-epic".into(), "target epic".into());
    epic.task_type = TaskType::Epic;
    epic.branch = Some("epic/live-target".into());
    epic.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-edba".into(),
        target_branch: "main".into(),
    });
    store.add(&epic).expect("add epic");

    core.cas_task_create(Parameters(child_request("new child", epic.id.clone())))
        .await
        .expect("create child under epic");
    let child = store
        .list(None)
        .expect("list tasks")
        .into_iter()
        .find(|task| task.title == "new child")
        .expect("created child");
    assert_eq!(
        child
            .deliverables
            .work_target
            .expect("child target")
            .target_branch,
        "epic/live-target",
        "a later close must check the branch the child will merge into"
    );
}

#[tokio::test]
async fn cas_ddbb_create_inherits_only_an_eligible_active_binding() {
    use cas_types::{Agent, AgentRole, ClaimResult, Dependency, DependencyType, WorkTarget};
    let _env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().expect("isolated host registry");
    const LANE: &str = "epic/burn-down-v57-ships-as-3-72-non-regression-follow-cas-09fb";
    for case in [
        "default",
        "no-lease",
        "expired",
        "blocked",
        "other-agent",
        "explicit-epic",
        "explicit-target",
        "empty-epic",
        "standalone-active",
    ] {
        let (_temp, repo) = epic_lane_repo();
        let root = epic_lane_cas_root(&repo);
        // Trains are opt-in (GH #1613); this case covers riding one.
        std::fs::write(root.join("config.toml"),
            "[project]\ncanonical_id = \"github.com/example/epic-lane\"\n\n[factory]\nrelease_train = true\n").unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let store = core.open_task_store().unwrap();
        let agents = core.open_agent_store().unwrap();
        agents
            .register(&Agent::new_with_role(
                "filing-worker".into(),
                "qa-worker".into(),
                AgentRole::Worker,
            ))
            .unwrap();
        agents
            .register(&Agent::new("peer-worker".into(), "peer-worker".into()))
            .unwrap();
        core.set_agent_id_for_testing("filing-worker".into());
        let target = crate::mcp::tools::core::task::repo_context::declare_work_target(
            &root,
            Some(repo.to_str().unwrap()),
            Some(LANE),
        )
        .unwrap()
        .unwrap();
        let mut epic = Task::new("cas-09fb".into(), "Existing release train".into());
        epic.task_type = TaskType::Epic;
        epic.branch = Some("epic/parent-live-lane".into());
        epic.deliverables.work_target = Some(WorkTarget {
            target_branch: "main".into(),
            ..target.clone()
        });
        store.add(&epic).unwrap();
        let mut alternate = epic.clone();
        alternate.id = "cas-4ca3".into();
        alternate.branch = Some("epic/alternate-release".into());
        store.add(&alternate).unwrap();
        let mut active = Task::new(
            "cas-active-qa".into(),
            "Validate rendering control paths".into(),
        );
        active.status = if case == "blocked" {
            TaskStatus::Blocked
        } else {
            TaskStatus::InProgress
        };
        active.deliverables.work_target = Some(target.clone());
        store.add(&active).unwrap();
        if case != "standalone-active" {
            let mut dep = Dependency::new(
                active.id.clone(),
                epic.id.clone(),
                DependencyType::ParentChild,
            );
            dep.created_by = Some("filing-worker".into());
            store.add_dependency(&dep).unwrap();
        }
        if case != "no-lease" {
            let holder = if case == "other-agent" {
                "peer-worker"
            } else {
                "filing-worker"
            };
            assert!(matches!(
                agents
                    .try_claim(
                        &active.id,
                        holder,
                        if case == "expired" { -3600 } else { 600 },
                        None
                    )
                    .unwrap(),
                ClaimResult::Success(_)
            ));
        }
        // A held older task's still-live lease must not compete with current work.
        let mut held = Task::new(
            "cas-priority-held".into(),
            "Parked maintenance checkpoint".into(),
        );
        held.status = TaskStatus::Blocked;
        held.deliverables.work_target = Some(WorkTarget {
            target_branch: "epic/held-release".into(),
            ..target.clone()
        });
        store.add(&held).unwrap();
        agents
            .try_claim(&held.id, "filing-worker", 600, None)
            .unwrap();

        let mut request = plain_task_request("Followup discovered during QA");
        request.epic = match case {
            "explicit-epic" => Some(alternate.id.clone()),
            "empty-epic" => Some(String::new()),
            _ => None,
        };
        let explicit_target = case == "explicit-target";
        let response = text(
            core.cas_task_create_with_target(
                request,
                explicit_target.then(|| repo.to_str().unwrap()),
                explicit_target.then_some("release/operator"),
                false,
            )
            .await
            .unwrap(),
        );
        let child = store
            .list(None)
            .unwrap()
            .into_iter()
            .find(|t| t.title == "Followup discovered during QA")
            .unwrap();
        let parent = store.get_parent_epic(&child.id).unwrap().map(|t| t.id);
        let inherits = matches!(case, "default" | "standalone-active");
        let expected_epic = match case {
            "default" => Some(epic.id.clone()),
            "explicit-epic" => Some(alternate.id.clone()),
            _ => None,
        };
        assert_eq!(parent, expected_epic, "{case}: {response}");
        let expected_branch = match case {
            "default" | "standalone-active" => LANE,
            "explicit-epic" => "epic/alternate-release",
            "explicit-target" => "release/operator",
            _ => "main",
        };
        assert_eq!(
            child
                .deliverables
                .work_target
                .as_ref()
                .unwrap()
                .target_branch,
            expected_branch,
            "{case}: {response}"
        );
        if inherits {
            assert_eq!(
                child.deliverables.work_target.as_ref(),
                Some(&target),
                "exact active target, including its repository binding"
            );
            assert!(
                response.contains("Inherited")
                    && response.contains(&active.id)
                    && response.contains(LANE),
                "{response}"
            );
            assert!(!response.contains("WORK TARGET DEFAULTED"), "{response}");
            if case == "default" {
                assert_eq!(
                    response.replace(&child.id, "cas-new").trim(),
                    include_str!(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/../docs/design/cli/task-create-inheritance.capture.txt"
                    ))
                    .trim(),
                    "real create receipt matches the terminal capture"
                );
            }
        } else {
            assert!(
                !response.contains("Inherited"),
                "explicit or ineligible context must not claim inherited binding: {case}: {response}"
            );
        }
    }
}

#[tokio::test]
async fn cas_ddbb_standard_start_keeps_followups_on_its_epic_lane() {
    use cas_types::{Agent, Dependency, DependencyType, WorkTarget};
    let _env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().expect("isolated host registry");
    let mut failures = Vec::new();
    for case in ["child-and-parent", "epic-only", "new-epic"] {
        let (_temp, repo) = epic_lane_repo();
        let root = epic_lane_cas_root(&repo);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let store = core.open_task_store().unwrap();
        let agents = core.open_agent_store().unwrap();
        agents
            .register(&Agent::new("filing-agent".into(), "qa-agent".into()))
            .unwrap();
        core.set_agent_id_for_testing("filing-agent".into());
        let target = crate::mcp::tools::core::task::repo_context::declare_work_target(
            &root,
            Some(repo.to_str().unwrap()),
            Some("epic/current-release"),
        )
        .unwrap()
        .unwrap();
        let mut epic = Task::new("cas-current".into(), "Existing release train".into());
        epic.task_type = TaskType::Epic;
        epic.branch = Some("epic/current-release".into());
        epic.deliverables.work_target = Some(WorkTarget {
            target_branch: "main".into(),
            ..target.clone()
        });
        store.add(&epic).unwrap();
        let start_id = if case == "child-and-parent" {
            let mut child = Task::new("cas-active-qa".into(), "Validate rendering".into());
            child.deliverables.work_target = Some(target.clone());
            store.add(&child).unwrap();
            store
                .add_dependency(&Dependency::new(
                    child.id.clone(),
                    epic.id.clone(),
                    DependencyType::ParentChild,
                ))
                .unwrap();
            child.id
        } else {
            epic.id.clone()
        };
        core.cas_task_start(Parameters(IdRequest {
            id: start_id.clone(),
        }))
        .await
        .expect("real Standard start claims its epic too");
        let leases = agents.list_agent_leases("filing-agent").unwrap();
        assert!(
            leases
                .iter()
                .any(|lease| lease.task_id == epic.id && lease.is_valid())
        );
        assert_eq!(leases.len(), if case == "child-and-parent" { 2 } else { 1 });
        let mut request = plain_task_request("Independent diagnostics followup");
        if case == "new-epic" {
            request.task_type = "epic".into();
        }
        let result = core.cas_task_create(Parameters(request)).await;
        let response = match result {
            Ok(response) => text(response),
            Err(error) => {
                failures.push(format!("{case}: create refused: {error}"));
                continue;
            }
        };
        let created = store
            .list(None)
            .unwrap()
            .into_iter()
            .find(|task| task.title == "Independent diagnostics followup")
            .unwrap();
        let parent = store
            .get_parent_epic(&created.id)
            .unwrap()
            .map(|task| task.id);
        if case == "new-epic" {
            let lane = created
                .branch
                .as_deref()
                .expect("new epic gets its own lane");
            if parent.is_some()
                || lane == "epic/current-release"
                || created
                    .deliverables
                    .work_target
                    .as_ref()
                    .map(|target| target.target_branch.as_str())
                    != Some(lane)
                || response.contains("Inherited")
            {
                failures.push(format!("{case}: new epic inherited old binding: {response}; parent={parent:?}; target={:?}", created.deliverables.work_target));
            }
        } else if parent.as_deref() != Some("cas-current")
            || created.deliverables.work_target.as_ref() != Some(&target)
            || !response.contains("Inherited")
            || !response.contains(&start_id)
        {
            failures.push(format!(
                "{case}: wrong binding: {response}; parent={parent:?}; target={:?}",
                created.deliverables.work_target
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn cas_ddbb_disagreeing_active_bindings_require_an_explicit_binding() {
    use cas_types::{Agent, Dependency, DependencyType};
    let _env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().expect("isolated host registry");
    for disagreement in ["none", "epic", "target"] {
        let (_temp, repo) = epic_lane_repo();
        let root = epic_lane_cas_root(&repo);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let store = core.open_task_store().unwrap();
        let agents = core.open_agent_store().unwrap();
        agents
            .register(&Agent::new("filing-worker".into(), "qa-worker".into()))
            .unwrap();
        core.set_agent_id_for_testing("filing-worker".into());
        let target = crate::mcp::tools::core::task::repo_context::declare_work_target(
            &root,
            Some(repo.to_str().unwrap()),
            Some("epic/release"),
        )
        .unwrap()
        .unwrap();
        for id in ["cas-parent-a", "cas-parent-b"] {
            let mut epic = Task::new(id.into(), id.into());
            epic.task_type = TaskType::Epic;
            epic.deliverables.work_target = Some(target.clone());
            store.add(&epic).unwrap();
        }
        for (index, id) in ["cas-active-a", "cas-active-b"].into_iter().enumerate() {
            let mut task = Task::new(id.into(), id.into());
            task.status = TaskStatus::InProgress;
            let mut bound = target.clone();
            if index == 1 && disagreement == "target" {
                bound.target_branch = "release/other".into();
            }
            task.deliverables.work_target = Some(bound);
            store.add(&task).unwrap();
            let parent = if index == 1 && disagreement == "epic" {
                "cas-parent-b"
            } else {
                "cas-parent-a"
            };
            let mut dep = Dependency::new(id.into(), parent.into(), DependencyType::ParentChild);
            dep.created_by = Some("filing-worker".into());
            store.add_dependency(&dep).unwrap();
            agents.try_claim(id, "filing-worker", 600, None).unwrap();
        }
        let before = store.list(None).unwrap().len();
        let result = core
            .cas_task_create(Parameters(plain_task_request("Diagnose successor binding")))
            .await;
        if disagreement == "none" {
            let response = text(result.unwrap());
            let child = store
                .list(None)
                .unwrap()
                .into_iter()
                .find(|t| t.title == "Diagnose successor binding")
                .unwrap();
            assert_eq!(
                store.get_parent_epic(&child.id).unwrap().unwrap().id,
                "cas-parent-a",
                "{response}"
            );
        } else {
            let error =
                result.expect_err("must not guess a release train for conflicting active work");

            assert_eq!(
                store.list(None).unwrap().len(),
                before,
                "refusal persists no child"
            );
            let mut explicit = plain_task_request("Deliberate standalone diagnostics");
            explicit.epic = Some(String::new());
            core.cas_task_create(Parameters(explicit))
                .await
                .expect("explicit standalone choice bypasses ambiguity");
        }
    }
}

/// A repo with a commit on `main` and a bare `origin`, for epic-lane
/// tests. Returns the temp dir (keep it alive) and the repo path.
fn epic_lane_repo() -> (TempDir, std::path::PathBuf) {
    let temp = TempDir::new().expect("temp project");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    let origin = temp.path().join("origin.git");
    epic_lane_git(&repo, &["init", "-q", "-b", "main"]);
    epic_lane_git(&repo, &["config", "user.email", "test@cas.test"]);
    epic_lane_git(&repo, &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.join("seed.txt"), "seed\n").expect("seed");
    epic_lane_git(&repo, &["add", "seed.txt"]);
    epic_lane_git(&repo, &["commit", "-q", "-m", "seed"]);
    epic_lane_git(
        temp.path(),
        &["init", "-q", "--bare", origin.to_str().expect("utf-8 origin")],
    );
    epic_lane_git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    epic_lane_git(&repo, &["push", "-q", "-u", "origin", "main"]);
    (temp, repo)
}

/// The project's `.cas` inside the repo, so an epic created without a
/// target finds the repository as its project root, with a project id.
fn epic_lane_cas_root(repo: &std::path::Path) -> std::path::PathBuf {
    let cas_root = repo.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("cas root");
    // The origin is a local bare repo, which has no normalizable URL, so
    // name the project for the WorkTarget selector.
    std::fs::write(
        cas_root.join("config.toml"),
        "[project]\ncanonical_id = \"github.com/example/epic-lane\"\n",
    )
    .expect("project config");
    cas_root
}

fn epic_lane_git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = crate::bounded_process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// GH #1216 (cas-cf8e0): the supervisor pushed `epic/violet-log-hygiene`
/// and created the epic with it as target_branch. The epic must deliver
/// there: it is epic.branch, a child inherits it, worktree_merge's
/// resolution lands on it, and no auto lane is created.
#[tokio::test]
async fn epic_create_adopts_an_explicit_epic_target_as_its_lane_gh_1216() {
    let _env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().expect("initialize isolated host registry");
    let (_temp, repo) = epic_lane_repo();
    // The lane exists on origin only, a commit ahead of main.
    epic_lane_git(&repo, &["checkout", "-q", "-b", "epic/violet-log-hygiene"]);
    std::fs::write(repo.join("lane.txt"), "lane\n").expect("lane change");
    epic_lane_git(&repo, &["add", "lane.txt"]);
    epic_lane_git(&repo, &["commit", "-q", "-m", "lane start"]);
    let lane_tip = epic_lane_git(&repo, &["rev-parse", "HEAD"]);
    epic_lane_git(&repo, &["push", "-q", "origin", "epic/violet-log-hygiene"]);
    epic_lane_git(&repo, &["checkout", "-q", "main"]);
    epic_lane_git(&repo, &["branch", "-q", "-D", "epic/violet-log-hygiene"]);

    let core = CasCore::with_daemon(epic_lane_cas_root(&repo), None, None);
    let created = core
        .cas_task_create_with_target(
            epic_request("Violet burn-down log hygiene", "deliver to the pushed lane"),
            Some(repo.to_str().expect("repo utf8")),
            Some("epic/violet-log-hygiene"),
            false,
        )
        .await
        .expect("create epic");
    let receipt = format!("{created:?}");
    assert!(receipt.contains("Epic lane adopted: epic/violet-log-hygiene"), "{receipt}");
    assert!(!receipt.contains("Epic branch created"), "{receipt}");
    let store = core.open_task_store().expect("task store");
    let epic = store
        .list(None)
        .expect("list tasks")
        .into_iter()
        .find(|task| task.title == "Violet burn-down log hygiene")
        .expect("created epic");
    assert_eq!(epic.branch.as_deref(), Some("epic/violet-log-hygiene"));
    assert_eq!(
        epic.deliverables
            .work_target
            .as_ref()
            .map(|target| target.target_branch.as_str()),
        Some("epic/violet-log-hygiene"),
        "the displayed Target and the lane are the same branch"
    );
    let epic_branches = epic_lane_git(&repo, &["branch", "--list", "epic/*"]);
    assert_eq!(
        epic_branches.trim_start_matches(['*', ' ']),
        "epic/violet-log-hygiene",
        "no auto lane: {epic_branches}"
    );
    assert_eq!(
        epic_lane_git(&repo, &["rev-parse", "epic/violet-log-hygiene"]),
        lane_tip,
        "the local lane starts at the pushed tip"
    );

    core.cas_task_create_with_target(
        child_request("Log hygiene child", epic.id.clone()),
        None,
        None,
        true,
    )
    .await
    .expect("create child");
    let child = store
        .list(None)
        .expect("list tasks")
        .into_iter()
        .find(|task| task.title == "Log hygiene child")
        .expect("created child");
    assert_eq!(
        child
            .deliverables
            .work_target
            .as_ref()
            .map(|target| target.target_branch.as_str()),
        Some("epic/violet-log-hygiene"),
        "the child inherits the adopted lane"
    );
    assert_eq!(
        crate::mcp::tools::core::task::repo_context::inherited_work_target_from_epic(&epic)
            .map(|target| target.target_branch)
            .as_deref(),
        Some("epic/violet-log-hygiene"),
        "spawn and worktree_merge follow epic.branch"
    );
}

#[tokio::test]
async fn removed_epic_worktree_recovers_recorded_delivery_lane_g10() {
    use crate::mcp::CasService;
    use cas_types::{Agent, AgentRole, EpicBranchOrigin, WorkTarget};
    use crate::mcp::tools::core::task::repo_context;

    let mut env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let (temp, repo) = epic_lane_repo();
    let root = epic_lane_cas_root(&repo);
    env.set("CAS_ROOT", &root);
    std::fs::write(root.join("config.toml"), concat!(
        "[project]\ncanonical_id = \"github.com/example/epic-lane\"\n",
        "[worktrees]\nenabled = true\n",
        "[verification]\nenabled = false\n",
    )).unwrap();
    std::fs::write(repo.join(".git/info/exclude"), ".cas/\n").unwrap();
    let durable = "epic/recovery-cas-g10";
    epic_lane_git(&repo, &["checkout", "-qb", durable]);
    epic_lane_git(&repo, &["commit", "--allow-empty", "-qm", "delivery lane advanced"]);
    let durable_tip = epic_lane_git(&repo, &["rev-parse", "HEAD"]);
    epic_lane_git(&repo, &["push", "-q", "origin", durable]);
    epic_lane_git(&repo, &["checkout", "-q", "main"]);

    let core = CasCore::with_daemon(root.clone(), None, None);
    let agents = core.open_agent_store().unwrap();
    agents.register(&Agent::new_with_role("sup-id".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    core.set_agent_id_for_testing("sup-id".into());
    let tasks = core.open_task_store().unwrap();
    let mut epic = Task::new("cas-g10".into(), "Worktree recovery epic".into());
    epic.task_type = TaskType::Epic;
    epic.branch = Some(durable.into());
    epic.risk = vec![cas_types::TaskRisk::None];
    let target = WorkTarget {
        repo_selector: "project:github.com/example/epic-lane".into(),
        target_branch: durable.into(),
    };
    epic.deliverables.work_target = Some(target.clone());
    epic.deliverables.epic_branch_origin = Some(EpicBranchOrigin {
        branch: durable.into(), host: "fixture".into(), device_id: None,
    });
    tasks.add(&epic).unwrap();
    core.cas_task_start(Parameters(IdRequest { id: epic.id.clone() })).await.unwrap();
    let mut epic = tasks.get(&epic.id).unwrap();
    let worktrees = core.open_worktree_store().unwrap();
    let mut worktree = worktrees.get(epic.worktree_id.as_deref().unwrap()).unwrap();
    let temporary = "cas/cas-g10";
    assert_eq!(epic.branch.as_deref(), Some(temporary));
    assert!(worktree.path.is_dir());
    assert_eq!(repo_context::resolve_repo_context(&root, &target).unwrap().target_branch, temporary);

    core.cas_task_create_with_target(
        child_request("Inherited worktree child", epic.id.clone()), None, None, true,
    ).await.unwrap();
    let child = tasks.get_subtasks(&epic.id).unwrap().pop().unwrap();
    assert_eq!(child.deliverables.work_target.as_ref().unwrap().target_branch, temporary);
    let mut standalone = Task::new("cas-standalone".into(), "Standalone delivery".into());
    standalone.deliverables.work_target = Some(target.clone());
    standalone.deliverables.work_target_pinned = true;
    tasks.add(&standalone).unwrap();

    core.worktree_manager().unwrap().abandon(&mut worktree, false).unwrap();
    worktrees.update(&worktree).unwrap();
    assert_eq!(tasks.get(&epic.id).unwrap().branch.as_deref(), Some(temporary));
    assert_eq!(repo_context::effective_epic_branch_in_repo(&root, &repo, &epic), Some(durable));

    // An unrelated pin, a surviving ref, or disagreeing provenance must
    // keep their original meaning. Then restore the affected row.
    let pin = WorkTarget { target_branch: "main".into(), ..target.clone() };
    assert_eq!(repo_context::resolve_repo_context(&root, &pin).unwrap().target_branch, "main");
    epic_lane_git(&repo, &["branch", temporary, "main"]);
    assert_eq!(repo_context::resolve_repo_context(&root, &target).unwrap().target_branch, temporary);
    epic_lane_git(&repo, &["branch", "-D", temporary]);
    epic.deliverables.epic_branch_origin.as_mut().unwrap().branch = "epic/other".into();
    tasks.update(&epic).unwrap();
    assert_eq!(repo_context::resolve_repo_context(&root, &target).unwrap().target_branch, temporary);
    epic.deliverables.epic_branch_origin.as_mut().unwrap().branch = durable.into();
    tasks.update(&epic).unwrap();

    for (task, name) in [(&child, "child-worker"), (&standalone, "independent-worker")] {
        let (qa_repo, qa_branch) = crate::qa_batch::task_context(&root, task).unwrap();
        assert_eq!(qa_repo, repo.canonicalize().unwrap());
        assert_eq!(qa_branch, durable);
        let checkout = temp.path().join(name);
        epic_lane_git(&repo, &["worktree", "add", "-qb", &format!("factory/{name}"), checkout.to_str().unwrap(), "main"]);
        let mut worker = Agent::new_with_role(name.into(), name.into(), AgentRole::Worker);
        worker.metadata.insert("clone_path".into(), checkout.to_str().unwrap().into());
        agents.register(&worker).unwrap();
        let worker_core = CasCore::with_daemon(root.clone(), None, None);
        worker_core.set_agent_id_for_testing(worker.id);
        let start = worker_core.cas_task_start(Parameters(IdRequest { id: task.id.clone() })).await.unwrap();
        assert_ne!(start.is_error, Some(true), "{start:?}");
        let start = tasks.get(&task.id).unwrap().deliverables.factory_branch_start.unwrap();
        assert_eq!(start.base_sha, durable_tip);
    }

    let mut child = tasks.get(&child.id).unwrap();
    child.status = TaskStatus::Closed;
    child.deliverables.factory_branch_anchor = Some(durable_tip.clone());
    tasks.update(&child).unwrap();
    let service = CasService::new(core, None);
    let status = service.factory_request(Parameters(serde_json::from_value(serde_json::json!({
        "action": "epic_status", "id": epic.id,
    })).unwrap())).await.unwrap();
    let status = text(status);
    assert!(status.contains(&format!("Parent branch: {durable}")), "{status}");
    assert!(status.contains(&format!("epic_shipping: shipped default={durable}")), "{status}");
    epic_lane_git(&repo, &["push", "-q", "origin", &format!("{durable}:main")]);
    let close = service.task(Parameters(serde_json::from_value(serde_json::json!({
        "action": "close", "id": epic.id, "reason": "Delivery measured against the recorded epic lane",
    })).unwrap())).await.unwrap();
    assert_ne!(close.is_error, Some(true), "{close:?}");
    assert_eq!(tasks.get(&epic.id).unwrap().status, TaskStatus::Closed, "{close:?}");

    epic_lane_git(&repo, &["push", "-q", "origin", "--delete", durable]);
    epic_lane_git(&repo, &["branch", "-D", durable]);
    let git = GitOperations::new(repo);
    let missing = worker_start_target_base(&git, durable).unwrap_err();
    assert!(missing.contains("exists neither locally nor on origin"), "{missing}");
}

/// GH #1216: an explicit target outside epic/ (here a staging branch)
/// stays the epic's base (cas-3afc), and the receipt says plainly where
/// deliveries land instead.
#[tokio::test]
async fn epic_create_names_the_lane_when_an_explicit_target_is_its_base_gh_1216() {
    let _env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().expect("initialize isolated host registry");
    let (_temp, repo) = epic_lane_repo();
    epic_lane_git(&repo, &["branch", "staging"]);
    epic_lane_git(&repo, &["push", "-q", "origin", "staging"]);
    let core = CasCore::with_daemon(epic_lane_cas_root(&repo), None, None);
    let created = core
        .cas_task_create_with_target(
            epic_request("Staging based epic", "cut a lane from staging"),
            Some(repo.to_str().expect("repo utf8")),
            Some("staging"),
            false,
        )
        .await
        .expect("create epic");
    let receipt = format!("{created:?}");
    let epic = core
        .open_task_store()
        .expect("task store")
        .list(None)
        .expect("list tasks")
        .into_iter()
        .find(|task| task.title == "Staging based epic")
        .expect("created epic");
    let lane = epic.branch.expect("an auto lane is still cut from a base target");
    assert!(lane.starts_with("epic/staging-based-epic-"), "{lane}");
    assert!(receipt.contains("Epic branch created"), "{receipt}");
    assert!(
        receipt.contains(&format!(
            "Deliveries land on {lane}; 'staging' is its base and the epic's PR target"
        )),
        "{receipt}"
    );

    // No explicit target: unchanged, and no base note.
    let created = core
        .cas_task_create(Parameters(epic_request("Implicit epic", "no target")))
        .await
        .expect("create epic");
    let receipt = format!("{created:?}");
    assert!(receipt.contains("Epic branch created: epic/implicit-epic-"), "{receipt}");
    assert!(!receipt.contains("Deliveries land on"), "{receipt}");
}

/// cas-3afc (GH #298): an epic's branch must start at the explicitly
/// declared target, not the repository default branch.
#[tokio::test]
async fn epic_create_bases_on_declared_staging_target_cas_3afc() {
    use crate::bounded_process::Command;

    // Work-target declaration writes to the host-scoped registry. Keep
    // that registry private to this test so a populated developer HOME
    // cannot mask the missing-schema failure seen in clean CI runners.
    let _env = TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().expect("initialize isolated host registry");
    let temp = TempDir::new().expect("temp project");
    let repo = temp.path();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "test@cas.test"]);
    git(&["config", "user.name", "Cassy Test"]);
    git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/example/staging-target.git",
    ]);
    std::fs::write(repo.join("seed.txt"), "seed\n").expect("seed");
    git(&["add", "seed.txt"]);
    git(&["commit", "-q", "-m", "seed"]);
    git(&["checkout", "-q", "-b", "staging"]);
    std::fs::write(repo.join("staging.txt"), "staging-only\n").expect("staging change");
    git(&["add", "staging.txt"]);
    git(&["commit", "-q", "-m", "staging baseline"]);
    let staging_tip = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "staging"])
            .current_dir(repo)
            .output()
            .expect("resolve staging")
            .stdout,
    )
    .expect("staging sha utf8")
    .trim()
    .to_string();
    git(&["checkout", "-q", "main"]);

    let core = CasCore::with_daemon(repo.to_path_buf(), None, None);
    core.cas_task_create_with_target(
        epic_request("Staging delivery epic", "must begin at staging"),
        Some(repo.to_str().expect("repo utf8")),
        Some("staging"),
        false,
    )
    .await
    .expect("create staging epic");
    let epic = core
        .open_task_store()
        .expect("open task store")
        .list(None)
        .expect("list tasks")
        .into_iter()
        .find(|task| task.title == "Staging delivery epic")
        .expect("created epic");
    let branch = epic.branch.expect("epic branch persisted");
    let branch_tip = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", &branch])
            .current_dir(repo)
            .output()
            .expect("resolve epic branch")
            .stdout,
    )
    .expect("branch sha utf8")
    .trim()
    .to_string();

    assert_eq!(branch_tip, staging_tip, "epic must be cut from staging");
    assert_eq!(
        epic.deliverables
            .work_target
            .as_ref()
            .map(|target| target.target_branch.as_str()),
        Some("staging")
    );
}

#[tokio::test]
async fn epic_create_surfaces_matching_memory_in_its_response() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_NAME", Some("related-recall-response-test")),
        ("CAS_SESSION_ID", Some("related-recall-response-test")),
    ]);
    let temp = TempDir::new().expect("temp project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    add_memory(
        &core,
        "m-recall-memory",
        "Avoid duplicate timeline work",
        "The timeline import plan is already implemented; verify it before creating work.",
    );

    let response = text(
        core.cas_task_create(Parameters(epic_request(
            "Timeline import follow-up",
            "Plan timeline import work for the next release.",
        )))
        .await
        .expect("create epic"),
    );

    let repeated = text(core.cas_task_create_with_target(epic_request(
        "Timeline import follow-up again", "Plan timeline import work for the next release."
    ), None, None, true).await.expect("repeat create"));
    assert!(!repeated.contains("m-recall-memory"), "repeated memory: {repeated}");
    assert!(response.contains("Related prior context:"), "{response}");
    assert!(response.contains("m-recall-memory"), "{response}");
    assert!(
        response.contains("Avoid duplicate timeline work"),
        "{response}"
    );
}

/// cas-3e41 (GH #993): a qa-labelled task's create receipt and its
/// worker's durable start notes carry the standing golden-set memory.
/// A response in the same session does not repeat the create receipt.
#[tokio::test]
async fn qa_task_create_and_start_carry_the_golden_set_memory_cas_3e41() {
    use cas_store::{SqliteStore, Store};
    use cas_types::{Rule, ShareScope};

    let session = "related-recall-response-test";
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_NAME", session);
    env.set("CAS_SESSION_ID", session);
    let temp = TempDir::new().expect("temp project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let store = SqliteStore::open(temp.path()).unwrap();
    store.init().unwrap();

    let team_memory = Entry {
        title: Some("Authorized QA checkout instructions".into()),
        team_id: Some("checkout-team".into()),
        share: Some(ShareScope::Team),
        ..Entry::new("m-team-checkout".into(), "QA checkout flow accepted details.".into())
    };
    let (scope, state) = crate::memory_recall::test_fixtures::authorize_team_memory(
        temp.path(), &store, &team_memory,
    );
    let retained_ids = std::iter::once(team_memory.id.clone())
        .chain((1..30).map(|index| format!("{}{index}", team_memory.id)));
    let retained = retained_ids.map(|id| Entry {
        id,
        title: Some("Retained checkout flow pass".into()),
        content: "QA checkout flow pass walk checkout flow release. Retained team detail.".into(),
        ..team_memory.clone()
    });
    let personal = Entry {
        title: Some("QA golden test data".into()),
        share: Some(ShareScope::Private),
        ..Entry::new(
            "m-golden-set".into(),
            "Every qa pass judges checkout against the golden test data set, never ad-hoc fixtures.".into(),
        )
    };
    let entries: Vec<_> = retained.chain(std::iter::once(personal)).collect();
    for entry in &entries {
        store.add(entry).unwrap();
    }
    let index = core.open_search_index().unwrap();
    index.index_entries_batch(&entries).unwrap();
    let rule = Rule::new("rule-checkout".into(), "Keep screenshots for the checkout flow.".into());
    core.open_rule_store().unwrap().add(&rule).unwrap();
    index.index_rule(&rule).unwrap();

    let authorized = core.related_recall_context("qa checkout flow", None, false).unwrap();
    assert!(authorized.contains("[m-team-checkout]"), "{authorized}");
    assert!(authorized.contains("QA checkout flow accepted details."), "{authorized}");

    store.record_memory_scope_access(&scope, Some(&state), false).unwrap();
    drop(index);
    drop(core);
    drop(store);
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let mut request = plain_task_request("Checkout flow pass");
    request.labels = Some("qa".to_string());
    request.description = Some("Walk the checkout flow before the release.".to_string());
    let created = text(
        core.cas_task_create(Parameters(request))
            .await
            .expect("create qa task"),
    );
    assert!(created.contains("Related prior context:"), "{created}");
    assert!(created.contains("m-golden-set"), "{created}");
    assert!(created.contains("rule-checkout"), "{created}");

    let task_id = core
        .open_task_store()
        .expect("open task store")
        .list(None)
        .expect("list tasks")
        .into_iter()
        .find(|task| task.title == "Checkout flow pass")
        .expect("created task")
        .id;
    let started = text(
        core.cas_task_start(Parameters(IdRequest { id: task_id.clone() }))
            .await
            .expect("start qa task"),
    );
    assert!(!started.contains("m-golden-set"), "the same session already saw this memory: {started}");
    let saved = core.open_task_store().unwrap().get(&task_id).unwrap();
    assert!(saved.notes.contains("never ad-hoc fixtures."), "complete recalled instructions must be recoverable");
    assert!(saved.notes.contains("rule-checkout"), "{}", saved.notes);
    for context in [&created, &started, &saved.notes] {
        for marker in [
            team_memory.id.as_str(),
            "Retained checkout flow pass",
            "Retained team detail.",
            "Authorized QA checkout instructions",
        ] {
            assert!(!context.contains(marker), "{context}");
        }
    }
    assert!(cas_mcp_server::host::host().claim_session_item(
        temp.path(), session, &team_memory.id,
    ));
}

#[test]
fn task_recall_query_leads_with_labels_and_drops_filler() {
    let query = task_recall_query(
        "Checkout flow pass",
        &["qa".to_string()],
        "Walk the checkout flow before you see the next release.",
    );
    let terms: Vec<&str> = query.split(' ').collect();
    assert_eq!(terms.first(), Some(&"qa"));
    assert!(terms.contains(&"checkout") && terms.contains(&"release"), "{query}");
    for filler in ["the", "you", "see", "next", "before"] {
        assert!(!terms.contains(&filler), "{filler} in {query}");
    }
}

#[tokio::test]
async fn stakeholder_source_create_names_the_slack_claim_owner_cas_12c1() {
    use crate::coordination::external_work::{CONTRACT_SCHEMA, SqliteRequestJournal};
    use crate::types::{Agent, AgentRole};
    let _env = TestEnvGuard::temp_home();
    let temp = TempDir::new().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let beta = Agent::new_with_role("reg-supervisor-beta-07".into(), "beta".into(), AgentRole::Supervisor);
    core.open_agent_store().unwrap().register(&beta).unwrap();
    core.set_agent_id_for_testing(beta.id.clone());
    crate::cloud::set_canonical_id_in_config_toml(temp.path(), "github.com/richards-llc/cassy").unwrap();
    let source = "https://richards-llc.slack.com/archives/C08COORD01/p1760616000123456";
    let contract: serde_json::Value = serde_json::from_str(include_str!("../../tests/fixtures/coordination_contract/v1/external_work--claim.json")).unwrap();
    // pin: the coordination v1 fixture names its cross-machine ownership refusal case.
    let mut held = contract["cases"].as_array().unwrap().iter().find(|case| case["name"] == "held by a peer").unwrap()["response"]["payload"].clone();
    let owner = held["receipt"]["visible_owner"]["label"].as_str().unwrap().to_owned();
    held["receipt"]["expires_at"] = serde_json::json!((chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339());
    let journal = SqliteRequestJournal::open(temp.path()).unwrap();
    let request = "00000002-2222-4222-8222-000000000002";
    journal.prepare(request, "claim", &serde_json::json!({
        "schema":CONTRACT_SCHEMA,"project_id":"github.com/richards-llc/cassy",
        "external_ref":source,"actor":{"registration_id":beta.id},
    })).unwrap();
    journal.record_result(request, &held, None).unwrap();
    let tasks = core.open_task_store().unwrap();
    let mut synced = crate::types::Task::new("cas-synced".into(), "Already synchronized task".into());
    synced.external_ref = Some(source.into());
    tasks.add(&synced).unwrap();
    for role in [AgentRole::Standard, AgentRole::Director, AgentRole::Supervisor, AgentRole::Worker] {
        let mut actor = beta.clone();
        actor.role = role;
        core.open_agent_store().unwrap().update(&actor).unwrap();
        for entry in ["create", "assign", "start", "claim", "transfer"] {
            // A supervisor can start epics; ordinary execution remains worker-only.
            synced.task_type = if role == AgentRole::Supervisor && entry == "start" {
                crate::types::TaskType::Epic
            } else { crate::types::TaskType::Task };
            tasks.update(&synced).unwrap();
            let result = match entry {
                "create" => {
                    let mut req = described_task_request("Investigate independent scheduler regression", "Fix the failing callback path.");
                    req.external_ref = Some(source.into());
                    core.cas_task_create(Parameters(req)).await
                }
                "assign" => core.cas_task_update(Parameters(serde_json::from_value::<crate::mcp::tools::TaskUpdateRequest>(serde_json::json!({"id":synced.id,"assignee":"new-worker"})).unwrap())).await,
                "start" => core.cas_task_start(Parameters(IdRequest { id: synced.id.clone() })).await,
                "claim" => core.cas_task_claim(Parameters(crate::mcp::tools::TaskClaimRequest {task_id:synced.id.clone(),duration_secs:600,reason:None})).await,
                _ => core.cas_task_transfer(Parameters(serde_json::from_value::<crate::mcp::tools::TaskTransferRequest>(serde_json::json!({"task_id":synced.id,"to_agent":"new-worker"})).unwrap())).await,
            };
            let response = result.map(text).unwrap_or_else(|error| error.message.to_string());
            assert!(response.contains(&owner), "{role}/{entry}: {response}");
            // pin: the ownership warning must identify the caller's source.
            assert!(response.contains(source), "{role}/{entry}: {response}");
            assert_eq!(tasks.list(None).unwrap().len(), 1);
            assert_eq!(tasks.get(&synced.id).unwrap().status, crate::types::TaskStatus::Open);
            assert!(tasks.get(&synced.id).unwrap().assignee.is_none());
        }
    }
}

/// cas-dd56 item 1: a task whose title names its issue records it as
/// external_ref; prose mentions only produce a hint.
#[tokio::test]
async fn task_create_records_the_title_issue_as_external_ref_cas_dd56() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_NAME", Some("issue-ref-test")),
        ("CAS_SESSION_ID", Some("issue-ref-test")),
    ]);
    let temp = TempDir::new().expect("temp project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let find = |title: &str| {
        core.open_task_store()
            .expect("open task store")
            .list(None)
            .expect("list tasks")
            .into_iter()
            .find(|task| task.title == title)
            .expect("created task")
    };

    let response = text(
        core.cas_task_create(Parameters(described_task_request(
            "Richards-LLC/cassy#1216: epic create ignores target_branch",
            "Children land on an auto lane.",
        )))
        .await
        .expect("create titled task"),
    );
    assert_eq!(
        find("Richards-LLC/cassy#1216: epic create ignores target_branch")
            .external_ref
            .as_deref(),
        Some("https://github.com/Richards-LLC/cassy/issues/1216")
    );
    assert!(response.contains("external_ref set to https://github.com/Richards-LLC/cassy/issues/1216"), "{response}");

    let diagnosis_title = "Richards-LLC/cassy#2582: Diagnose quiet-gated supervisor directives";
    let response = text(
        core.cas_task_create(Parameters(described_task_request(
            diagnosis_title,
            "Unresolved. Read-only diagnosis before any edit.",
        )))
        .await
        .expect("create diagnosis task"),
    );
    assert_eq!(
        find(diagnosis_title).external_ref.as_deref(),
        Some("https://github.com/Richards-LLC/cassy/issues/2582")
    );
    let hint = |binding| crate::issue_reconcile::ExternalRefHint::Set {
        url: "https://github.com/Richards-LLC/cassy/issues/2582".into(),
        issue: "Richards-LLC/cassy#2582".into(),
        binding,
    };
    assert!(
        response.contains(&crate::issue_reconcile::external_ref_hint_note(&hint(
            crate::issue_reconcile::IssueBinding::Title
        ))),
        "{response}"
    );
    assert!(
        !response.contains(&crate::issue_reconcile::external_ref_hint_note(&hint(
            crate::issue_reconcile::IssueBinding::ClosingKeyword
        ))),
        "{response}"
    );

    let response = text(
        core.cas_task_create(Parameters(described_task_request(
            "Render scheduler caps output frames",
            "Fixes Richards-LLC/cassy#1210.",
        )))
        .await
        .expect("create prose task"),
    );
    assert_eq!(find("Render scheduler caps output frames").external_ref, None);
    assert!(
        response.contains("cites Richards-LLC/cassy#1210 but has no external_ref"),
        "{response}"
    );

    let mut explicit = described_task_request(
        "Richards-LLC/cassy#1171: explicit ref wins",
        "",
    );
    explicit.external_ref = Some("https://example.test/ticket/7".into());
    let response = text(core.cas_task_create(Parameters(explicit)).await.expect("create"));
    assert_eq!(
        find("Richards-LLC/cassy#1171: explicit ref wins").external_ref.as_deref(),
        Some("https://example.test/ticket/7")
    );
    assert!(!response.contains("🔗"), "{response}");
}

#[tokio::test]
async fn epic_create_with_no_prior_match_preserves_legacy_response_shape() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_AGENT_NAME", Some("related-recall-response-test")),
        ("CAS_SESSION_ID", Some("related-recall-response-test")),
    ]);
    let temp = TempDir::new().expect("temp project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);

    let response = text(
        core.cas_task_create(Parameters(epic_request(
            "Unique no-match epic",
            "This phrase has no prior matching context.",
        )))
        .await
        .expect("create epic"),
    );

    let task = core
        .open_task_store()
        .expect("open task store")
        .list(None)
        .expect("list created task")
        .into_iter()
        .find(|task| task.title == "Unique no-match epic")
        .expect("created epic");
    assert_eq!(
        response,
        format!("Created task: {} - Unique no-match epic (P2)", task.id),
        "no-match receipt must remain byte-identical to the legacy response"
    );
}

/// GH #1316: the reworded cas-04f4 plan must see the peer's cas-e88d
/// before any local task is written, even when the epic is only in Cloud.
#[tokio::test]
async fn reworded_epic_warns_before_write_for_cloud_peer_scope_cas_dea7() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_FACTORY_MODE", None), ("CAS_FACTORY_SESSION", None),
        ("CAS_SESSION_ID", Some("proud-cheetah-76")),
        ("CAS_AGENT_NAME", Some("proud-cheetah-76")),
    ]);
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"gabber-studio\"\n").unwrap();
    let core = CasCore::with_daemon(root.to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let server = MockServer::start().await;
    crate::cloud::CloudConfig {
        endpoint: server.uri(), token: Some("fixture-token".into()),
        team_id: Some("team-1".into()), ..Default::default()
    }.save_to_cas_dir(root).unwrap();
    let scope = "Map the live product and retire superseded legacy flows flags and code paths using 38 removal decisions from the live-product map.";
    let title = "EPIC: Legacy out — the current flow is the product; map every legacy flow, flag and code path it superseded, then retire them";
    let mut epic = Task::new("cas-e88d".into(), "EPIC: Live-product cleanup — 10 live problems + removal decisions from the live-product map".into());
    epic.task_type = TaskType::Epic;
    epic.origin_project = Some("gabber-studio".into());
    epic.description = scope.into();
    epic.epic_verification_owner = Some("patient-badger-31".into());
    let mut child = Task::new("cas-open-child".into(), "Retire superseded legacy routes".into());
    child.origin_project = Some("gabber-studio".into());
    let mut closed = child.clone();
    closed.id = "cas-closed-child".into();
    closed.status = TaskStatus::Closed;
    let mut completed = epic.clone();
    completed.id = "cas-completed-plan".into();
    completed.title = title.into();
    completed.status = TaskStatus::Closed;
    let mut foreign = epic.clone();
    foreign.id = "cas-foreign-plan".into();
    foreign.title = title.into();
    foreign.origin_project = Some("another-project".into());
    let tasks: Vec<_> = [epic.clone(), child.clone(), closed.clone(), completed.clone(), foreign.clone()].into_iter().map(|task| {
        let mut raw = serde_json::to_value(task).unwrap();
        raw["project_id"] = serde_json::json!("gabber-studio");
        raw
    }).collect();
    let edges: Vec<_> = [child.id.clone(), closed.id.clone()].into_iter().map(|id| {
        let edge = crate::types::Dependency::new(id, epic.id.clone(), crate::types::DependencyType::ParentChild);
        let mut raw = serde_json::to_value(edge).unwrap();
        raw["project_id"] = serde_json::json!("gabber-studio");
        raw
    }).collect();
    for (collection, rows) in [("tasks", serde_json::json!(tasks)), ("task_dependencies", serde_json::json!(edges))] {
        Mock::given(method("GET")).and(path("/api/teams/team-1/sync/pull"))
            .and(query_param("project_id", "gabber-studio")).and(query_param("types", collection))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({(collection):rows})))
            .expect(1)
            .mount(&server).await;
    }
    let request = epic_request(
        title,
        &format!("The current flow is the product. {scope}"),
    );
    let warning = core.cas_task_create(Parameters(request.clone())).await
        .expect_err("the peer's reworded open epic must warn before writing");
    for required in ["EPIC", "cas-e88d", "patient-badger-31", "cas-open-child", "Retire superseded legacy routes", "confirm_warning=true"] {
        assert!(warning.message.contains(required), "missing {required}: {warning:?}");
    }
    assert!(!warning.message.contains("cas-closed-child"), "{warning:?}");
    assert!(store.list(None).unwrap().is_empty(), "warning must not persist the new epic or pulled inventory");
    // The same check also works offline against the local inventory.
    crate::cloud::CloudConfig::default().save_to_cas_dir(root).unwrap();
    for task in [&epic, &child, &closed, &completed, &foreign] {
        store.add(task).unwrap();
    }
    store.add_dependency(&crate::types::Dependency::new(child.id.clone(), epic.id.clone(), crate::types::DependencyType::ParentChild)).unwrap();
    let local_warning = core.cas_task_create(Parameters(request.clone())).await.unwrap_err();
    assert!(local_warning.message.contains("cas-e88d") && local_warning.message.contains("cas-open-child"), "{local_warning:?}");
    core.cas_task_create_with_target(request, None, None, true).await.unwrap();
    assert_eq!(store.list(None).unwrap().len(), 6, "explicit confirmation permits the intentional epic");
    // Terminal plans and foreign scopes do not block a new plan.
    for mut task in store.list(None).unwrap() {
        if task.id != foreign.id {
            task.status = TaskStatus::Closed;
            store.update(&task).unwrap();
        }
    }
    core.cas_task_create(Parameters(epic_request(title, scope))).await.unwrap();
}

#[tokio::test]
async fn epic_create_preserves_open_feature_duplicate_warning_cas_dea7() {
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_FACTORY_MODE", None), ("CAS_FACTORY_SESSION", None),
    ]);
    let temp = TempDir::new().unwrap();
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let scope = "Migrate refund readers in payments.service.ts:412 and refunds.controller.ts:88 to read paymentIntentId from the payments table";
    let mut feature = described_task_request("Consolidate paymentIntentId refund readers", scope);
    feature.task_type = "feature".into();
    core.cas_task_create(Parameters(feature)).await.unwrap();
    let warning = core.cas_task_create(Parameters(epic_request(
        "EPIC: unify refund payment lookup", scope,
    ))).await.expect_err("epic creation must still check open features");

    assert_eq!(core.open_task_store().unwrap().list(None).unwrap().len(), 1, "refusal must not create the epic");
}

#[tokio::test]
async fn epic_create_requires_confirmation_when_cloud_inventory_is_unavailable_cas_dea7() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_FACTORY_MODE", None), ("CAS_FACTORY_SESSION", None),
    ]);
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"gabber-studio\"\n").unwrap();
    let core = CasCore::with_daemon(root.to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    let mut local = Task::new("cas-local-search".into(), "Restore the product search index".into());
    local.task_type = TaskType::Epic;
    local.epic_verification_owner = Some("search-supervisor".into());
    store.add(&local).unwrap();
    let server = MockServer::start().await;
    crate::cloud::CloudConfig {
        endpoint: server.uri(), token: Some("fixture-token".into()),
        team_id: Some("team-1".into()), ..Default::default()
    }.save_to_cas_dir(root).unwrap();
    // The refusal reads the inventory once; the confirmed create reads it
    // again to audit its G-148 override (cas-b5cd, dc1d07bac9).
    Mock::given(method("GET")).respond_with(ResponseTemplate::new(503))
        .expect(2).mount(&server).await;
    let request = epic_request("Restore the product search index", "Rebuild missing conversation search documents.");
    let warning = core.cas_task_create(Parameters(request.clone())).await.unwrap_err();
    for required in ["EPIC INVENTORY WARNING", "DUPLICATE EPIC WARNING", "cas-local-search", "search-supervisor", "confirm_warning=true"] {
        assert!(warning.message.contains(required), "missing {required}: {warning:?}");
    }
    assert!(warning.message.contains("http_status=503"), "the failed request's status is reported: {warning:?}");
    assert_eq!(store.list(None).unwrap().len(), 1, "outage and local overlap must both be reported before writing");
    core.cas_task_create_with_target(request, None, None, true).await.unwrap();
    assert_eq!(store.list(None).unwrap().len(), 2);
}

/// GH #2560: Cloud's whole project history (172 MB of tasks on cas-src)
/// outlived the admission deadline. With a completed pull on record, only
/// the changes since it are requested and merge over the local mirror.
#[tokio::test]
async fn epic_create_reads_only_cloud_changes_since_last_pull_gh2560() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_FACTORY_MODE", None), ("CAS_FACTORY_SESSION", None),
    ]);
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"gabber-studio\"\n").unwrap();
    let core = CasCore::with_daemon(root.to_path_buf(), None, None);
    let store = core.open_task_store().unwrap();
    store.init().unwrap();
    // The peer's child reached this machine with an earlier pull.
    let mut child = Task::new("cas-open-child".into(), "Retire superseded legacy routes".into());
    child.origin_project = Some("gabber-studio".into());
    store.add(&child).unwrap();
    let server = MockServer::start().await;
    crate::cloud::CloudConfig {
        endpoint: server.uri(), token: Some("fixture-token".into()),
        team_id: Some("team-1".into()), ..Default::default()
    }.save_to_cas_dir(root).unwrap();
    let watermark = "2026-12-04T13:50:11.487Z";
    let queue = crate::cloud::SyncQueue::open(root).unwrap();
    queue.init().unwrap();
    queue.set_metadata("last_team_pull_at_team-1_gabber-studio", watermark).unwrap();

    let scope = "Map the live product and retire superseded legacy flows flags and code paths using 38 removal decisions from the live-product map.";
    let mut epic = Task::new("cas-e88d".into(), "EPIC: Live-product cleanup — 10 live problems + removal decisions from the live-product map".into());
    epic.task_type = TaskType::Epic;
    epic.origin_project = Some("gabber-studio".into());
    epic.description = scope.into();
    epic.epic_verification_owner = Some("patient-badger-31".into());
    let edge = crate::types::Dependency::new(child.id.clone(), epic.id.clone(), crate::types::DependencyType::ParentChild);
    for (collection, mut row) in [
        ("tasks", serde_json::to_value(&epic).unwrap()),
        ("task_dependencies", serde_json::to_value(&edge).unwrap()),
    ] {
        row["project_id"] = serde_json::json!("gabber-studio");
        // Requests without the watermark match nothing, so the whole
        // history read the incident hit is a refusal here.
        Mock::given(method("GET")).and(path("/api/teams/team-1/sync/pull"))
            .and(query_param("project_id", "gabber-studio")).and(query_param("types", collection))
            .and(query_param("since", watermark))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({(collection): [row]})))
            .expect(1)
            .mount(&server).await;
    }

    let warning = core.cas_task_create(Parameters(epic_request(
        "EPIC: Legacy out — the current flow is the product; map every legacy flow, flag and code path it superseded, then retire them",
        &format!("The current flow is the product. {scope}"),
    ))).await.expect_err("the peer's changed epic must warn");
    for required in ["cas-e88d", "patient-badger-31", "cas-open-child"] {
        assert!(warning.message.contains(required), "missing {required}: {warning:?}");
    }
    assert_eq!(store.list(None).unwrap().len(), 1, "the delta must not be persisted");
}

/// GH #2560: the incident was a missed deadline, not a refusal. The
/// warning names the deadline so the operator can tell it from an outage.
#[tokio::test]
async fn epic_inventory_warning_names_the_missed_deadline_gh2560() {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_FACTORY_MODE", None), ("CAS_FACTORY_SESSION", None),
    ]);
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"gabber-studio\"\n").unwrap();
    let core = CasCore::with_daemon(root.to_path_buf(), None, None);
    core.open_task_store().unwrap().init().unwrap();
    let server = MockServer::start().await;
    crate::cloud::CloudConfig {
        endpoint: server.uri(), token: Some("fixture-token".into()),
        team_id: Some("team-1".into()), ..Default::default()
    }.save_to_cas_dir(root).unwrap();
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(3)))
        .mount(&server).await;

    let warning = core.cas_task_create(Parameters(epic_request(
        "Restore the product search index", "Rebuild missing conversation search documents.",
    ))).await.expect_err("an unread inventory must require confirmation");
    assert!(warning.message.contains("timeout=2s"), "the missed deadline is reported: {warning:?}");
}

#[tokio::test]
async fn recent_other_epic_plan_requires_confirmation_before_creating_child() {
    let temp = TempDir::new().expect("temp project");
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_SESSION_ID", "planning-supervisor-one");
    env.set("CAS_AGENT_NAME", "planning-supervisor-one");
    let first = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    first
        .cas_task_create(Parameters(epic_request(
            "Planning race test epic",
            "Exercise the concurrent-supervisor planning lock.",
        )))
        .await
        .expect("create epic");
    let epic_id = first
        .open_task_store()
        .expect("task store")
        .list(None)
        .expect("list tasks")
        .into_iter()
        .find(|task| task.title == "Planning race test epic")
        .expect("created epic")
        .id;
    first
        .cas_task_create(Parameters(child_request(
            "First supervisor child",
            epic_id.clone(),
        )))
        .await
        .expect("first supervisor plans child");

    // Rebinding this caller's own tasks is not another supervisor's plan.
    for method in ["update", "dep_add"] {
        let store = first.open_task_store().unwrap();
        let id = format!("cas-own-{method}");
        store.add(&Task::new(id.clone(), format!("Existing repair {method}"))).unwrap();
        if method == "update" {
            let update = serde_json::from_value(serde_json::json!({"id": id, "epic": epic_id})).unwrap();
            first.cas_task_update(Parameters(update)).await.unwrap();
        } else {
            first.cas_task_dep_add(Parameters(DependencyRequest { from_id: id, to_id: epic_id.clone(), dep_type: "parent-child".into() })).await.unwrap();
        }
        first.cas_task_create(Parameters(child_request(format!("Own subsequent plan {method}").as_str(), epic_id.clone())))
            .await.expect("the caller's own binding update must not trigger a planning race");
    }

    let store = first.open_task_store().unwrap();
    store.add(&Task::new("cas-anonymous-old".into(), "Historical parent link".into())).unwrap();
    let mut legacy = Dependency::new("cas-anonymous-old".into(), epic_id.clone(), DependencyType::ParentChild);
    legacy.created_by = Some("mcp".into());
    store.add_dependency(&legacy).unwrap();
    first.cas_task_create(Parameters(child_request("Current supervisor followup", epic_id.clone())))
        .await.expect("anonymous historical metadata is not evidence of another planner");

    // A parallel MCP instance resolves the same registered caller.
    let parallel = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    parallel.cas_task_create(Parameters(child_request("Own parallel child", epic_id.clone())))
        .await.expect("the same supervisor's other MCP instance is not a competitor");

    env.set("CAS_SESSION_ID", "planning-supervisor-two");
    env.set("CAS_AGENT_NAME", "planning-supervisor-two");
    let second = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    let warning = second
        .cas_task_create(Parameters(child_request(
            "Second supervisor child",
            epic_id.clone(),
        )))
        .await
        .expect_err("recent competing plan must require confirmation");
    assert!(warning.message.contains("planning-supervisor-one"), "{}", warning.message);

    let mut duplicate_request = child_request("First supervisor child", epic_id.clone());
    duplicate_request.epic = None;
    let duplicate = second
        .cas_task_create(Parameters(duplicate_request))
        .await
        .expect_err("identical open title must require confirmation");

    second
        .cas_task_create_with_target(
            child_request("Intentional second supervisor child", epic_id),
            None,
            None,
            true,
        )
        .await
        .expect("explicit confirmation permits the intentional child");
}

#[test]
fn related_recall_is_bounded_by_result_count_and_character_cap() {
    let _env = TestEnvGuard::with_vars(&[("CAS_SESSION_ID", "bounded-recall")]);
    let temp = TempDir::new().expect("temp project");
    let core = CasCore::with_daemon(temp.path().to_path_buf(), None, None);
    for index in 0..6 {
        add_memory(
            &core,
            &format!("m-recall-bound-{index}"),
            &format!("Recall bound result {index}"),
            &format!("bounded recall shared keyword {}", "x".repeat(700)),
        );
    }

    add_memory(&core, "m-weak-match", "Incidental keyword", "Keyword belongs to an unrelated outage.");
    assert!(core.related_recall("unrelated bounded").is_none(), "single incidental matches stay quiet");
    let response = core
        .related_recall("bounded recall shared keyword")
        .expect("matching recall");
    assert!(response.len() <= RELATED_RECALL_CHAR_CAP + 32, "{response}");
    assert_eq!(
        response.matches("- Memory [").count(),
        RELATED_RECALL_LIMIT,
        "{response}"
    );
}
