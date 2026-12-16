//! MCP tests from `crates/cas-mcp-server/src/tools/core/artifact.rs` that need the `cas` application.

use crate::mcp::CasCore;
use cas_store::SqliteArtifactStore;
use rmcp::handler::server::wrapper::Parameters;

#[tokio::test]
async fn artifact_revoke_supervisor_tombstone_cas_6d35() {
    use crate::test_env_guard::TestEnvGuard;
    use crate::mcp::tools::service::CasService;
    use cas_store::{AgentStore, NewArtifact};
    use cas_types::{Agent, AgentRole, AgentStatus};
    let mut env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let file = temp.path().join("harmless.txt");
    std::fs::write(&file, "disposable evidence only\n").unwrap();
    let (sha256, size_bytes) = crate::artifacts::digest_file(&file).unwrap();
    let store = SqliteArtifactStore::open(&root).unwrap();
    for id in ["art-6d35", "art-6d36", "art-6d37", "art-6d38"] {
        store.record_local(&NewArtifact {
            id: id.into(), task_id: "cas-6d35".into(), name: "harmless.txt".into(),
            mime: "text/plain".into(), size_bytes, sha256: sha256.clone(),
        }).unwrap();
    }
    store.mark_uploaded("art-6d37", "cloud-uploaded").unwrap();
    store.mark_uploaded("art-6d38", "cloud-committed").unwrap();
    store.mark_committed("art-6d38", None).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    agents.register(&Agent::new_with_role(
        "revoke-supervisor".into(), "supervisor".into(), AgentRole::Supervisor,
    )).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("revoke-supervisor".into());
    let service = CasService::new(core, None);
    let reason = "Disposable fixture cleanup";
    let request = serde_json::json!({"action":"revoke", "id":"art-6d35", "reason":reason});
    let response = service.artifact(Parameters(serde_json::from_value(request).unwrap()))
        .await.expect("registered supervisor can revoke a disposable artifact");
    let data = response.structured_content.unwrap();
    assert_eq!(data["local_state"], "revoked");
    assert_eq!(data["cloud_state"], "not_applicable");
    let first = serde_json::to_value(store.get("art-6d35").unwrap().unwrap()).unwrap();
    assert_eq!(first["revocation"]["actor_id"], "revoke-supervisor");
    assert_eq!(first["revocation"]["reason"], reason);
    let retry = serde_json::json!({"action":"revoke", "id":"art-6d35", "reason":"Retry cleanup"});
    service.artifact(Parameters(serde_json::from_value(retry).unwrap())).await.unwrap();
    let repeated = serde_json::to_value(store.get("art-6d35").unwrap().unwrap()).unwrap();
    assert_eq!(repeated["revocation"], first["revocation"]);
    let fetch = serde_json::json!({"action":"fetch", "id":"art-6d35", "task_id":"cas-6d35"});
    let error = service.artifact(Parameters(serde_json::from_value(fetch).unwrap())).await.unwrap_err();
    assert_eq!(error.data.unwrap()["state"], "artifact_revoked");
    env.set("CAS_AGENT_ROLE", "supervisor");
    for (id, role, status) in [
        ("worker", AgentRole::Worker, AgentStatus::Active),
        ("retired-supervisor", AgentRole::Supervisor, AgentStatus::Shutdown),
    ] {
        let mut agent = Agent::new_with_role(id.into(), id.into(), role);
        agent.status = status;
        agents.register(&agent).unwrap();
        let caller = CasCore::with_daemon(root.clone(), None, None);
        caller.set_agent_id_for_testing(id.into());
        let unauthorized = CasService::new(caller, None);
        for artifact_id in ["art-6d35", "art-6d36", "art-6d37", "art-6d38"] {
            let before = store.get(artifact_id).unwrap().unwrap();
            let request = serde_json::json!({"action":"revoke", "id":artifact_id, "reason":reason});
            let error = unauthorized.artifact(Parameters(serde_json::from_value(request).unwrap()))
                .await.unwrap_err();
            let data = error.data.unwrap();
            assert_eq!(data["rule_id"], "artifact_revoke_supervisor_only");
            assert_eq!(data["authority_stage"], "liveness");
            assert_eq!(store.get(artifact_id).unwrap().unwrap(), before);
        }
    }
    let anonymous = CasService::new(CasCore::with_daemon(root.clone(), None, None), None);
    for artifact_id in ["art-6d35", "art-6d36", "art-6d37", "art-6d38"] {
        let before = store.get(artifact_id).unwrap().unwrap();
        let request = serde_json::json!({"action":"revoke", "id":artifact_id, "reason":reason});
        let error = anonymous.artifact(Parameters(serde_json::from_value(request).unwrap())).await.unwrap_err();
        let data = error.data.unwrap();
        assert_eq!(data["rule_id"], "artifact_revoke_supervisor_only");
        assert_eq!(data["authority_stage"], "identity");
        assert_eq!(store.get(artifact_id).unwrap().unwrap(), before);
    }
    for artifact_id in ["art-6d36", "art-6d37", "art-6d38"] {
        let request = serde_json::json!({"action":"revoke", "id":artifact_id, "reason":reason});
        let response = service.artifact(Parameters(serde_json::from_value(request).unwrap())).await.unwrap();
        let expected = if artifact_id == "art-6d36" { "not_applicable" } else { "pending" };
        assert_eq!(response.is_error, Some(expected == "pending"));
        let data = response.structured_content.unwrap();
        assert_eq!(data["local_state"], "revoked");
        assert_eq!(data["cloud_state"], expected);
    }
}
