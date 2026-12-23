//! `qa_impact_checkout` tests that need nothing from the `cas` application.

use rmcp::handler::server::wrapper::Parameters;
use crate::test_fixtures::qa_impact_checkout::*;

#[tokio::test]
async fn cas_598f_show_and_start_read_assigned_checkout_metadata() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (dir, service, task, worker) = fixture(&mut env);
    for primary_has_registry in [false, true] {
        if primary_has_registry { registry(dir.path(), "PRIMARY-J"); }
        let answer = service.task(Parameters(serde_json::from_value(serde_json::json!({
            "action":"show", "id":task.id, "full":true,
        })).unwrap())).await.unwrap();
        let data = answer.structured_content.expect("current task metadata, independent of saved notes");
        assert_eq!(data["qa_impact"]["registry"]["present"], true);
        assert!(data["qa_impact"]["journeys"].as_array().unwrap().iter().any(|j| j["id"] == "WORKER-J"));
        assert!(!data["qa_impact"]["journeys"].as_array().unwrap().iter().any(|j| j["id"] == "PRIMARY-J"));
    }
    let started = service.task(Parameters(serde_json::from_value(serde_json::json!({
        "action":"start", "id":task.id, "brief":false,
    })).unwrap())).await.unwrap();
    assert_eq!(started.is_error, Some(false));
    let started = serde_json::to_string(&started).unwrap();
    assert!(started.contains("WORKER-J"), "{started}");
    let store = crate::store::open_task_store(&dir.path().join(".cas")).unwrap();
    let prose = "Long invariant statement ".repeat(16_000);
    store.patch_execution_state(&task.id, &serde_json::json!({
        "qa_impact": {"version":1,"head_sha":"a".repeat(40),"registry":{},"journeys":[],"raw":prose}
    })).unwrap();
    let snapshot = |revision, body: &str| format!(
        "[2026-12-11 16:15] [CAS_GATE_SNAPSHOT delivered-impact {revision}]\n{body}\n[CAS_GATE_SNAPSHOT_END]");
    store.append_trusted_note(&task.id, &snapshot(1, "superseded")).unwrap();
    store.append_note(&task.id, "[2026-12-11 16:16] keep progress").unwrap();
    let table = format!("| Journey | Status | Share | Invariants and evidence required |\n| WORKER-J | live | unknown | {prose} |");
    store.append_trusted_note(&task.id, &snapshot(2, &table)).unwrap();
    let history = store.get(&task.id).unwrap().notes;
    assert_eq!(history.matches("[CAS_GATE_SNAPSHOT delivered-impact").count(), 1);
    assert!(history.find("delivered-impact 2").unwrap() < history.find("keep progress").unwrap());
    for (full, raw) in [(false, false), (true, false), (true, true)] {
        let answer = service.task(Parameters(serde_json::from_value(serde_json::json!({
            "action":"show", "id":task.id, "full":full, "include_qa_impact":raw,
        })).unwrap())).await.unwrap();
        let wire = serde_json::to_string(&answer).unwrap();
        assert!(wire.len() <= 16_000, "{} bytes", wire.len());
        if !full {
            assert!(wire.contains("WORKER-J[ARRIVED]"), "{wire}");
        }
        if !raw {
            assert!(!wire.contains("Long invariant statement"));
        }
        if full {
            let data = answer.structured_content.unwrap();
            let text = data["text"].as_str().unwrap();
            if raw {
                assert!(text.contains("offset=0") && text.contains("include_qa_impact=true"));
                let page = service.task(Parameters(serde_json::from_value(serde_json::json!({
                    "action":"show", "id":task.id, "offset":1600, "include_qa_impact":true,
                })).unwrap())).await.unwrap();
                assert!(serde_json::to_string(&page).unwrap().contains("Long invariant statement"));
            } else {
                assert!(text.contains("keep progress") && text.contains("ARRIVED"));
            }
            let invariant = &data["qa_impact"]["journeys"][0]["invariants"][0];
            assert_eq!(invariant["id"], "ARRIVED");
            assert_eq!(invariant.get("statement").is_some(), raw);
        }
    }
    // A genuinely missing worker registry must not borrow the primary's.
    std::fs::remove_file(worker.join("docs/qa/journeys.yaml")).unwrap();
    let answer = service.task(Parameters(serde_json::from_value(serde_json::json!({
        "action":"show", "id":task.id, "full":true,
    })).unwrap())).await.unwrap();
    assert_eq!(answer.structured_content.unwrap()["qa_impact"]["registry"]["present"], false);
    // Even a registered worker cannot substitute a different repository.
    let foreign = tempfile::tempdir().unwrap();
    git(foreign.path(), &["init", "-qb", "main"]);
    registry(foreign.path(), "PRIMARY-J");
    let agents = crate::store::open_agent_store(&dir.path().join(".cas")).unwrap();
    let mut agent = agents.get("reader-session").unwrap();
    agent.metadata.insert("clone_path".into(), foreign.path().display().to_string());
    agents.update(&agent).unwrap();
    let answer = service.task(Parameters(serde_json::from_value(serde_json::json!({
        "action":"show", "id":task.id, "full":true,
    })).unwrap())).await.unwrap();
    let data = answer.structured_content.unwrap();
    assert!(data["qa_impact"].is_null());
    assert!(data["qa_impact_error"].is_string());
}
