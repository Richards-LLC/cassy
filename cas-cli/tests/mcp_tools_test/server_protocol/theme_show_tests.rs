use std::collections::BTreeMap;
use std::sync::Mutex;

use wiremock::matchers::{header, method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use cas::cloud::CloudConfig;
use cas::hub::{self, MachineEventBus, MachineEventKind};
use cas::mcp::{CasCore, CasService};
use cas::store::open_agent_store;
use cas::types::{Agent, AgentRole};
use crate::test_env_guard::TestEnvGuard;
use rmcp::handler::server::wrapper::Parameters;
use serde_json::{Value, json};

const SHOWS: &str = "/api/teams/team-a/shows";

fn machine(env: &TestEnvGuard, endpoint: &str, name: &str) -> CasService {
    let root = env.home().join(".cas");
    CloudConfig {
        endpoint: endpoint.to_owned(),
        token: Some("fixture-token".to_owned()),
        team_id: Some("team-a".to_owned()),
        ..Default::default()
    }
    .save_to_cas_dir(&root)
    .unwrap();
    let core = CasCore::with_daemon(root, None, None);
    core.set_agent_id_for_testing(name.into());
    open_agent_store(core.project_path())
        .unwrap()
        .register(&Agent::new_with_role(name.into(), name.into(), AgentRole::Standard))
        .unwrap();
    CasService::new(
        core,
        #[cfg(feature = "mcp-proxy")]
        None,
    )
}

async fn tool(service: &CasService, args: Value, error: Option<&str>) -> Value {
    let result = service
        .theme(Parameters(serde_json::from_value(args.clone()).unwrap()))
        .await
        .unwrap();
    let body = result.structured_content.unwrap();
    assert_eq!(
        result.is_error.unwrap_or(false),
        error.is_some(),
        "{args}: {body}"
    );
    assert_eq!(body["code"].as_str(), error, "{args}: {body}");
    body
}

async fn cloud_fixture(server: &MockServer) {
    let rows = Mutex::new(BTreeMap::from([
        (
            "release".to_owned(),
            json!({"name": "release", "description": "Cloud copy"}),
        ),
        (
            "Invalid".to_owned(),
            json!({"name": "Invalid", "description": "", "spec": {"shells": []}}),
        ),
    ]));
    Mock::given(path_regex(format!("^{SHOWS}(?:/[^/]+)?$")))
        .and(header("Authorization", "Bearer fixture-token"))
        .respond_with(move |request: &Request| {
            let mut rows = rows.lock().unwrap();
            let response = |status, body| ResponseTemplate::new(status).set_body_json(body);
            let missing = || response(404, json!({"error": "not_found"}));
            if request.url.path() == SHOWS && request.method.as_str() == "GET" {
                let listed: Vec<_> = rows.values().map(|entry| {
                    json!({"name": entry["name"], "description": entry["description"]})
                }).collect();
                return response(200, json!({"shows": listed}));
            }
            let encoded = request.url.path().strip_prefix(SHOWS).unwrap().trim_start_matches('/');
            let name = urlencoding::decode(encoded).unwrap().into_owned();
            match request.method.as_str() {
                "PUT" => {
                    let body: Value = request.body_json().unwrap();
                    assert_eq!(body["spec"]["name"], name);
                    assert!(body["machine"].as_str().is_some_and(|machine| !machine.is_empty()));
                    let entry = json!({"name": name, "description": body["description"], "spec": body["spec"]});
                    let status = if rows.insert(name, entry.clone()).is_none() { 201 } else { 200 };
                    response(status, json!({"show": entry}))
                }
                "GET" => rows.get(&name).map_or_else(missing, |entry| response(200, json!({"show": entry}))),
                "PATCH" => {
                    let body: Value = request.body_json().unwrap();
                    let new_name = body["name"].as_str().unwrap();
                    if !rows.contains_key(&name) {
                        return missing();
                    }
                    if new_name != name && rows.contains_key(new_name) {
                        return response(409, json!({"error": "name_taken"}));
                    }
                    let mut entry = rows.remove(&name).unwrap();
                    entry["name"] = json!(new_name);
                    entry["spec"]["name"] = json!(new_name);
                    rows.insert(new_name.to_owned(), entry.clone());
                    response(200, json!({"show": entry}))
                }
                "DELETE" if rows.remove(&name).is_some() => response(200, json!({"deleted": true})),
                "DELETE" => missing(),
                _ => ResponseTemplate::new(405),
            }
        })
        .mount(server)
        .await;
}

#[tokio::test]
async fn saved_shows_round_trip_through_the_tool_and_fire_on_the_target_hub() {
    let server = MockServer::start().await;
    cloud_fixture(&server).await;
    let endpoint = server.uri();
    let name = "Encore / 雪";
    let pairs = json!([[0, 0.5], [120, 0.9], [-120, 0.9]]);
    let custom = json!({"name": "Draft", "shells": [{"shape": "custom", "custom": pairs}]});
    {
        let env = TestEnvGuard::temp_home();
        let service = machine(&env, &endpoint, "machine-a");
        let fired = tool(
            &service,
            json!({"action": "celebrate", "show": custom}),
            None,
        )
        .await;
        let read = tool(&service, json!({"action": "read"}), None).await;
        assert_eq!(read["shows"][0]["seq"], fired["seq"]);
        assert_eq!(read["shows"][0]["author"]["name"], "machine-a");
        assert_eq!(
            read["vocabulary"]["show"]["example"]["shells"][0]["shape"],
            "heart"
        );
        tool(&service, json!({"action": "save_show", "name": name, "description": "A custom encore", "show_seq": fired["seq"]}), None).await;
        tool(&service, json!({"action": "save_show", "name": "Morning", "show": {"shells": [{"shape": "heart"}]}}), None).await;
        tool(
            &service,
            json!({"action": "save_show", "name": "Broken", "show": {"shells": []}}),
            Some("out_of_bounds"),
        )
        .await;
    }
    {
        let env = TestEnvGuard::temp_home();
        let service = machine(&env, &endpoint, "machine-b");
        let listed = tool(&service, json!({"action": "list_shows"}), None).await;
        assert_eq!(listed["shows"][0]["builtin"], true);
        assert_eq!(
            listed["shows"][1],
            json!({"name": name, "description": "A custom encore", "builtin": false})
        );
        assert_eq!(
            listed["shows"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|entry| entry["name"] == "release")
                .count(),
            1
        );
        tool(
            &service,
            json!({"action": "rename_show", "name": name, "new_name": "Morning"}),
            Some("library_name_taken"),
        )
        .await;
        let renamed = tool(
            &service,
            json!({"action": "rename_show", "name": name, "new_name": "Finale"}),
            None,
        )
        .await;
        assert_eq!(renamed["show"]["description"], "A custom encore");
        tool(
            &service,
            json!({"action": "play_show", "name": name}),
            Some("library_not_found"),
        )
        .await;
        tool(
            &service,
            json!({"action": "play_show", "name": "Invalid"}),
            Some("out_of_bounds"),
        )
        .await;

        let events = MachineEventBus::new(8);
        let mut clients = [events.subscribe(), events.subscribe()];
        let hub = hub::HubRuntimePaths::for_home(env.home());
        let _watcher = hub::watch_theme(hub.root(), events.clone()).unwrap();
        let fired = tool(
            &service,
            json!({"action": "play_show", "name": "Finale"}),
            None,
        )
        .await;
        assert_eq!(fired["seq"], 1);
        assert_eq!(fired["name"], "Finale");
        let limited = tool(
            &service,
            json!({"action": "celebrate", "show": "release"}),
            Some("show_rate_limited"),
        )
        .await;
        assert!(limited["retry_at"].is_string());
        for client in &mut clients {
            let event = tokio::time::timeout(std::time::Duration::from_secs(10), client.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(event.kind, MachineEventKind::ShowFired);
            let payload = event.payload.unwrap();
            assert_eq!(payload["seq"], fired["seq"]);
            assert_eq!(payload["author"]["name"], "machine-b");
            assert_eq!(payload["show"]["shells"][0]["custom"], pairs);
            assert_eq!(payload["show"]["shells"][0]["sparks"], 3);
        }
        assert_eq!(events.history().len(), 1);
        let deleted = tool(
            &service,
            json!({"action": "delete_show", "name": "Finale"}),
            None,
        )
        .await;
        assert_eq!(deleted, json!({"deleted": true}));
        tool(
            &service,
            json!({"action": "play_show", "name": "Finale"}),
            Some("library_not_found"),
        )
        .await;
    }
    {
        Mock::given(method("GET"))
            .and(path(format!("/offline{SHOWS}")))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        let env = TestEnvGuard::temp_home();
        let service = machine(&env, &format!("{endpoint}/offline"), "offline-machine");
        let listed = tool(&service, json!({"action": "list_shows"}), None).await;
        assert_eq!(listed["library_error"]["code"], "library_unavailable");
        assert_eq!(listed["shows"].as_array().unwrap().len(), 1);
        assert_eq!(listed["shows"][0]["name"], "release");
        for args in [
            json!({"action": "save_show", "name": " release ", "show": "release"}),
            json!({"action": "rename_show", "name": "release", "new_name": "New"}),
            json!({"action": "rename_show", "name": "Morning", "new_name": "release"}),
            json!({"action": "delete_show", "name": "release"}),
        ] {
            tool(&service, args, Some("builtin_show")).await;
        }
        let agents = open_agent_store(service.inner.project_path()).unwrap();
        let mut agent = agents.get("offline-machine").unwrap();
        agent.role = AgentRole::Worker;
        agents.update(&agent).unwrap();
        tool(
            &service,
            json!({"action": "play_show", "name": "release"}),
            Some("role_refused"),
        )
        .await;
        agent.role = AgentRole::Supervisor;
        agents.update(&agent).unwrap();
        let fired = tool(
            &service,
            json!({"action": "play_show", "name": "release"}),
            None,
        )
        .await;
        assert_eq!(fired["name"], "release");
        assert_eq!(fired["seq"], 1);
    }
    let requests = server.received_requests().await.unwrap();
    assert!(
        !requests
            .iter()
            .any(|request| request.url.path().starts_with("/offline")
                && request.url.path() != format!("/offline{SHOWS}"))
    );
}
