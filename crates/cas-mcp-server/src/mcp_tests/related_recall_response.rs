//! `related_recall_response` tests that need nothing from the `cas` application.
//! Moved from `cas-cli/src/mcp_app_tests/related_recall_response.rs`.

use crate::CasCore;
use crate::tools::core::task::lifecycle::{
    DUPLICATE_TITLE_SIMILARITY_THRESHOLD,
    task_recall_query,
    title_similarity,
};
use crate::tools::types::IdRequest;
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
