use super::*;
use cas_types::{Agent, AgentRole, AgentStatus};

fn agent(id: &str, name: &str, role: AgentRole, status: AgentStatus) -> Agent {
    let mut a = Agent::new(id.to_string(), name.to_string());
    a.role = role;
    a.status = status;
    a.last_heartbeat = chrono::Utc::now();
    a
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peer_epic_owner_transfer_uses_project_directory_cas_90d3() {
    use wiremock::{Mock, MockServer, ResponseTemplate};
    use wiremock::matchers::{method, path};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("local".into());
    let agents = core.open_agent_store().unwrap();
    agents.register(&Agent::new_with_role("local".into(), "local".into(), AgentRole::Supervisor)).unwrap();
    let tasks = core.open_task_store().unwrap();
    let mut epic = cas_types::Task::new("cas-peer-train".into(), "Peer transfer".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.epic_verification_owner = Some("local".into());
    tasks.add(&epic).unwrap();
    let server = MockServer::start().await;
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='github.com/acme/owner-transfer'\n").unwrap();
    crate::cloud::CloudConfig {
        endpoint: server.uri(), token: Some("fixture-token".into()), ..Default::default()
    }.save_to_cas_dir(&root).unwrap();
    let row = |id: &str, role: &str, project: &str, user: &str, age: i64| serde_json::json!({
        "id": id, "name": id, "agent_type": "primary", "status": "active", "active_tasks": 0,
        "last_heartbeat": (chrono::Utc::now()-chrono::Duration::seconds(age)).to_rfc3339(),
        "machine_id": "peer-box", "user_id": user,
        "metadata": {"role":role,"canonical_id":project,"factory_session":"peer-session","hostname":"peer-box"}
    });
    let project = "github.com/acme/owner-transfer";
    Mock::given(method("GET")).and(path("/api/agents"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"agents":[
            row("local","supervisor",project,"account",0),
            row("remote-a","supervisor",project,"account",0),
            row("remote-b","supervisor",project,"account",0),
            row("foreign","supervisor","github.com/acme/other","account",0),
            row("teammate","supervisor",project,"other-account",0),
            row("worker","worker",project,"account",0),
            row("stale","supervisor",project,"account",600)
        ]}))).mount(&server).await;
    for (selector, canonical) in [("remote-a", "remote-a"), ("remote-b@peer-box", "remote-b")] {
        let request = serde_json::from_value(serde_json::json!({"id":epic.id,"epic_verification_owner":selector})).unwrap();
        let response = core.cas_task_update(Parameters(request)).await.unwrap();
        assert_ne!(response.is_error, Some(true), "{response:?}");
        assert_eq!(tasks.get(&epic.id).unwrap().epic_verification_owner.as_deref(), Some(canonical));
    }
    for selector in ["foreign", "teammate", "worker", "stale", "missing"] {
        let request = serde_json::from_value(serde_json::json!({"id":epic.id,"epic_verification_owner":selector})).unwrap();
        assert!(core.cas_task_update(Parameters(request)).await.is_err(), "{selector}");
        assert_eq!(tasks.get(&epic.id).unwrap().epic_verification_owner.as_deref(), Some("remote-b"));
    }
    assert_eq!(agents.list(None).unwrap().len(), 1);
}

#[test]
fn test_bf98_normalize_assignee_empty_clears() {
    assert_eq!(normalize_assignee_update_value(""), None);
    assert_eq!(normalize_assignee_update_value("   \t  "), None);
    assert_eq!(
        normalize_assignee_update_value("  hv-scope  ").as_deref(),
        Some("hv-scope")
    );
    // Must never treat empty as a value that could session-id match.
    assert!(normalize_assignee_update_value("").is_none());
}

#[test]
fn test_cc74_normalize_trims_and_rejects_empty() {
    assert_eq!(
        normalize_epic_verification_owner("  owner-id  ").as_deref(),
        Some("owner-id")
    );
    assert_eq!(normalize_epic_verification_owner(""), None);
    assert_eq!(normalize_epic_verification_owner("   \t  "), None);
}

#[test]
fn test_cc74_unauthorized_caller_cannot_rewrite_owner() {
    let err = authorize_epic_owner_transfer_caller(
        Some("owner-id"),
        Some("other-id"),
        Some("other-name"),
        None,
        false,
    )
    .unwrap_err();
}

#[test]
fn test_cc74_unknown_caller_identity_fail_closed() {
    let err = authorize_epic_owner_transfer_caller(Some("owner-id"), None, None, None, false)
        .unwrap_err();

    // Whitespace-only identity facets also count as unknown.
    let err_ws = authorize_epic_owner_transfer_caller(
        Some("owner-id"),
        Some("  "),
        Some(""),
        None,
        true, // even supervisor role without real identity fails
    )
    .unwrap_err();
}

#[test]
fn test_cc74_current_owner_may_transfer() {
    assert!(
        authorize_epic_owner_transfer_caller(
            Some("owner-id"),
            Some("owner-id"),
            None,
            None,
            false,
        )
        .is_ok()
    );
    // Match by display name
    assert!(
        authorize_epic_owner_transfer_caller(
            Some("owner-sup"),
            None,
            Some("owner-sup"),
            None,
            false,
        )
        .is_ok()
    );
    // Match ignores surrounding whitespace on facets
    assert!(
        authorize_epic_owner_transfer_caller(
            Some("owner-id"),
            Some("  owner-id  "),
            None,
            None,
            false,
        )
        .is_ok()
    );
}

#[test]
fn test_cc74_supervisor_may_transfer_or_claim_unset() {
    assert!(
        authorize_epic_owner_transfer_caller(
            Some("owner-id"),
            Some("other-sup"),
            None,
            None,
            true,
        )
        .is_ok()
    );
    assert!(
        authorize_epic_owner_transfer_caller(None, Some("sup-id"), None, None, true,).is_ok()
    );
}

#[test]
fn test_cc74_non_supervisor_cannot_claim_unset_owner() {
    let err = authorize_epic_owner_transfer_caller(
        None,
        Some("worker-id"),
        Some("worker-1"),
        None,
        false,
    )
    .unwrap_err();
}

#[test]
fn test_cc74_target_must_be_live_supervisor_identity() {
    let sup = agent(
        "sup-1",
        "bold-merlin",
        AgentRole::Supervisor,
        AgentStatus::Active,
    );
    assert!(validate_epic_owner_target_agent(&sup, EPIC_OWNER_TARGET_STALE_SECS).is_ok());

    let director = agent(
        "dir-1",
        "director",
        AgentRole::Director,
        AgentStatus::Active,
    );
    assert!(validate_epic_owner_target_agent(&director, EPIC_OWNER_TARGET_STALE_SECS).is_ok());

    let worker = agent("w-1", "worker-1", AgentRole::Worker, AgentStatus::Active);
    let err =
        validate_epic_owner_target_agent(&worker, EPIC_OWNER_TARGET_STALE_SECS).unwrap_err();
    assert!(
        err.contains("cas-cc74"),
        "worker target must fail: {err}"
    );

    let mut dead = agent(
        "sup-dead",
        "dead-sup",
        AgentRole::Supervisor,
        AgentStatus::Shutdown,
    );
    let err =
        validate_epic_owner_target_agent(&dead, EPIC_OWNER_TARGET_STALE_SECS).unwrap_err();

    dead.status = AgentStatus::Active;
    dead.last_heartbeat = chrono::Utc::now() - chrono::Duration::seconds(10_000);
    let err =
        validate_epic_owner_target_agent(&dead, EPIC_OWNER_TARGET_STALE_SECS).unwrap_err();
}

#[test]
fn test_cc74_find_agent_by_id_or_name_unknown_fail_closed() {
    let agents = vec![
        agent(
            "sup-uuid",
            "OwnerSup",
            AgentRole::Supervisor,
            AgentStatus::Active,
        ),
        agent("w-uuid", "worker-1", AgentRole::Worker, AgentStatus::Active),
    ];
    assert_eq!(
        find_agent_for_epic_owner(&agents, "sup-uuid").map(|a| a.id.as_str()),
        Some("sup-uuid")
    );
    assert_eq!(
        find_agent_for_epic_owner(&agents, "ownersup").map(|a| a.id.as_str()),
        Some("sup-uuid")
    );
    assert!(find_agent_for_epic_owner(&agents, "missing").is_none());
    assert!(find_agent_for_epic_owner(&agents, "  ").is_none());
}

#[test]
fn test_cc74_audit_note_records_transfer() {
    let note = epic_owner_transfer_audit_note(Some("old-owner"), "new-owner", "caller-1");
    assert!(
        note.contains("DECISION")
            && note.contains("old-owner")
            && note.contains("new-owner")
            && note.contains("caller-1")
            && note.contains("cas-cc74"),
        "audit note shape wrong: {note}"
    );
    let note_unset = epic_owner_transfer_audit_note(None, "new-owner", "sup");
    assert!(
        note_unset.contains("<unset>") && note_unset.contains("new-owner"),
        "unset previous must be explicit: {note_unset}"
    );
}
