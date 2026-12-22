//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/proposals.rs` that need the `cas` application.

use cas_store::ExternalTaskDependencyStore;
use rmcp::handler::server::wrapper::Parameters;

use crate::cloud::task_proposals::{CreateTaskProposalRequest, TaskProposal, TaskProposalClient};
use crate::mcp::CasCore;
use crate::mcp::tools::core::task::proposals::materialize_accepted_proposal;
use crate::mcp::tools::core::task::proposals::tests::{
    core_with_foreign_task, core_with_role, pin_project, start,
};
use crate::mcp::tools::types::IdRequest;

/// cas-8a252 (GH #1275): an accepted proposal's task starts in its
/// attested target project with the proposer kept as origin_project and
/// the provenance unchanged. The same row in a third project, and a
/// foreign row with or without notes but no acceptance record, are still refused.
#[tokio::test]
async fn accepted_proposal_starts_in_its_target_and_foreign_rows_stay_fenced_cas_8a252() {
    // CI has none of these; clear them so a local run cannot pass on an
    // ambient session (CAS_SESSION_ID auto-registers a caller).
    let _env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&[
        ("CAS_SESSION_ID", None),
        ("CAS_AGENT_NAME", None),
        ("CAS_AGENT_ROLE", None),
        ("CAS_FACTORY_SESSION", None),
        ("CAS_FACTORY_MODE", None),
        ("CAS_SUPERVISOR_NAME", None),
        ("CAS_ROOT", None),
    ]);
    const ORIGIN: &str = "github.com/fixture/proposer";
    const TARGET: &str = "github.com/fixture/target";
    let proposal: TaskProposal = serde_json::from_value(serde_json::json!({
        "proposal_id": "proposal-8a252",
        "target_task_id": "cas-0123456789abcdef",
        "state": "accepted",
        "task": {"title": "Accepted work"},
        "provenance": {
            "server_attested": {
                "proposal_id": "proposal-8a252",
                "target_task_id": "cas-0123456789abcdef",
                "creator_user_id": "user-1",
                "team_id": "team-1",
                "origin_project_canonical_id": ORIGIN,
                "target_project_canonical_id": TARGET,
                "received_at": "2026-10-17T19:40:00Z",
                "client_request_id": "request-1"
            },
            "client_asserted": {}
        }
    }))
    .unwrap();
    let (accepted, _) = materialize_accepted_proposal(&proposal, TARGET).unwrap();
    let mut unattested = accepted.clone();
    unattested.notes.clear();
    for (project, task, has_acceptance, starts) in [
        (TARGET, &accepted, true, true),
        ("github.com/fixture/bystander", &accepted, false, false),
        (TARGET, &accepted, false, false),
        (TARGET, &unattested, false, false),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let cas_root = crate::store::init_cas_dir(temp.path()).unwrap();
        std::fs::write(cas_root.join("config.toml"), format!("[project]\ncanonical_id = {project:?}\n")).unwrap();
        let store = crate::store::open_task_store_local(&cas_root).unwrap();
        store.add(task).unwrap();
        // A registered caller, so the start never depends on ambient CAS_* state.
        let agents = crate::store::open_agent_store(&cas_root).unwrap();
        let worker = cas_types::Agent::new("worker-8a252".into(), "worker-8a252".into());
        agents.register(&worker).unwrap();
        let core = CasCore::with_daemon(cas_root.clone(), None, None);
        core.set_agent_id_for_testing(worker.id);
        if has_acceptance {
            core.store_accepted_proposal(&proposal, TARGET).unwrap();
        }
        // cas-11ba: the board, ready and the QA batch show exactly the
        // tasks this project may start.
        let empty = || serde_json::json!({});
        for (view, shown) in [
            ("ready", core.cas_task_ready(Parameters(serde_json::from_value(empty()).unwrap())).await),
            ("list", core.cas_task_list(Parameters(serde_json::from_value(empty()).unwrap())).await),
        ] {
            let shown = shown.unwrap();
            let rmcp::model::ContentBlock::Text(text) = &shown.content[0] else {
                panic!("{view} returns text");
            };
            assert_eq!(text.text.contains(&task.id), starts, "{view} in {project}: {}", text.text);
        }
        assert_eq!(
            crate::mcp::tools::core::task::task_owned_by_project(task, &cas_root, Some(project)),
            starts,
            "QA batch ownership in {project}"
        );
        let started = core.cas_task_start(Parameters(IdRequest { id: task.id.clone() })).await;
        assert_eq!(started.is_ok(), starts, "{project}, notes={}: {:?}", !task.notes.is_empty(), started.err());
        let stored = store.get(&task.id).unwrap();
        assert_eq!(stored.origin_project.as_deref(), Some(ORIGIN), "the proposer stays the origin");
        assert_eq!(stored.notes.matches("proposal_id: \"proposal-8a252\"").count(), usize::from(!task.notes.is_empty()));
    }
}

/// cas-3556: a proposal addressed by repository URL to a project whose
/// canonical id is a short name. The origin matches the server's
/// canonical receipt and records its blocker edge; the target accepts it
/// under any alias spelling; a worker starts it with no origin_project fix.
#[tokio::test]
async fn a_proposal_addressed_by_an_alias_is_matched_on_both_sides_and_starts_unchanged() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let alias = "github.com/richards-llc/cassy";
    let target_task_id = "cas-0123456789abcdef";
    let provenance = serde_json::json!({
        "server_attested": {
            "proposal_id": "proposal-1", "target_task_id": target_task_id,
            "creator_user_id": "user-1", "team_id": "team-1",
            "origin_project_canonical_id": "violet_ps",
            "target_project_canonical_id": "cas-src",
            "received_at": "2026-10-20T14:00:00.000Z", "client_request_id": "request-1"
        },
        "client_asserted": {}
    });
    let server = MockServer::start().await;
    Mock::given(method("POST")).and(path("/api/teams/team-1/task-proposals"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "proposal_id": "proposal-1", "target_task_id": target_task_id,
            "state": "proposed", "provenance": provenance,
        })))
        .mount(&server).await;
    Mock::given(method("GET")).and(path("/api/account/projects"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "projects": [{ "canonical_id": "cas-src", "aliases": [alias] }]
        })))
        .mount(&server).await;
    Mock::given(method("POST")).and(path("/api/teams/team-1/task-proposals/proposal-1/accept"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "proposal_id": "proposal-1", "target_task_id": target_task_id,
            "state": "accepted", "origin_project_canonical_id": "violet_ps",
            "target_project_canonical_id": "cas-src", "task": { "title": "Port the lint" },
            "provenance": provenance,
        })))
        .mount(&server).await;
    let client = TaskProposalClient::new(server.uri(), "token", "team-1");

    // Origin: the canonical receipt for an aliased target is accepted.
    let (_origin_dir, origin) = core_with_role(cas_types::AgentRole::Supervisor);
    let origin_task = cas_types::Task::new("cas-origin".into(), "Epic step".into());
    origin.open_task_store().unwrap().add(&origin_task).unwrap();
    let request = CreateTaskProposalRequest {
        client_request_id: "request-1".into(),
        origin_project_canonical_id: "violet_ps".into(),
        target_project_canonical_id: alias.into(),
        origin_session_id: "session-1".into(),
        origin_agent_id: "agent-1".into(),
        origin_agent_name: None,
        origin_agent_role: "supervisor".into(),
        client_version: "test".into(),
        client_build: "test".into(),
        task: serde_json::json!({ "title": "Port the lint" }),
        blocks_origin_task_id: Some("cas-origin".into()),
    };
    let create_client = client.clone();
    let response = tokio::task::spawn_blocking(move || create_client.create(&request))
        .await
        .unwrap()
        .unwrap();
    origin.record_origin_blocker("cas-origin", &response).unwrap();
    let edges = ExternalTaskDependencyStore::open(&origin.cas_root)
        .unwrap()
        .list_blocking_for_task("cas-origin")
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].target_project_canonical_id, "cas-src");

    // Target: the alias names this project, and a worker starts the task.
    let (_target_dir, target) = core_with_role(cas_types::AgentRole::Worker);
    pin_project(&target, &format!("aliases = [\"{alias}\"]"));
    assert_eq!(target.require_local_project(alias).unwrap(), "cas-src");
    let accepted = tokio::task::spawn_blocking(move || client.accept("proposal-1", "cas-src"))
        .await
        .unwrap()
        .unwrap();
    let task = target.store_accepted_proposal(&accepted, "cas-src").unwrap();
    assert_eq!(task.origin_project.as_deref(), Some("violet_ps"));
    target
        .cas_task_start(Parameters(IdRequest { id: target_task_id.into() }))
        .await
        .unwrap();
}

/// cas-3556: a pulled acceptance counts only for the task id its
/// server-attested provenance names.
#[tokio::test]
async fn a_pulled_acceptance_naming_another_task_id_grants_nothing() {
    let (_dir, core, foreign) = core_with_foreign_task();
    let pulled = |target_task_id: &str| {
        serde_json::json!({
            "id": "cas-foreign", "origin_project": "violet_ps", "project_id": "cas-src",
            "proposal_provenance": {
                "server_attested": {
                    "proposal_id": "proposal-1", "target_task_id": target_task_id,
                    "creator_user_id": "user-1", "team_id": "team-1",
                    "origin_project_canonical_id": "violet_ps",
                    "target_project_canonical_id": "cas-src",
                    "received_at": "2026-10-20T14:00:00.000Z", "client_request_id": "request-1"
                },
                "client_asserted": {}
            }
        })
    };
    crate::cloud::syncer::record_pulled_accepted_proposal(&core.cas_root, &pulled("cas-other"), "cas-src").unwrap();
    start(&core, &foreign.id).await.unwrap_err();

    crate::cloud::syncer::record_pulled_accepted_proposal(&core.cas_root, &pulled("cas-foreign"), "cas-src").unwrap();
    start(&core, &foreign.id).await.unwrap();
}
