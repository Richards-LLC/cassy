//! `related_recall_response` tests that need nothing from the `cas` application.
//! Moved from `cas-cli/src/mcp_app_tests/related_recall_response.rs`.

use crate::CasCore;
use crate::tools::core::task::lifecycle::{
    DUPLICATE_TITLE_SIMILARITY_THRESHOLD,
    task_recall_query,
    title_similarity,
};
use crate::tools::types::{IdRequest, SearchRequest};
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Dependency, DependencyType, Task, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ErrorCode};
use tempfile::TempDir;
use crate::test_fixtures::related_recall_response::*;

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
    assert_eq!(crate::tools::count_unheld_behind(repo, "epic/fixture"), Some(1));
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
        let target = crate::tools::core::task::repo_context::declare_work_target(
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
        let target = crate::tools::core::task::repo_context::declare_work_target(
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
