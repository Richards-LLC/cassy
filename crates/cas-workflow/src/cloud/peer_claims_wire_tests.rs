//! cas-f707: peer claims carry the project scope on the Cassy Cloud claim
//! route. The coordinator's own wire contract lives in `cas-cloud`.
use serde_json::json;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::cloud::{CloudConfig, PROJECT_SCOPE_KEY};

const REPO: &str = "github.com/acme/widgets";

fn lock_json(task: &str) -> serde_json::Value {
    json!({
        "id": "lock-1",
        "task_id": task,
        "agent_id": "sup-1",
        "status": "active",
        "expires_at": "2026-10-13T22:00:00Z",
        "renewed_at": "2026-10-13T21:30:00Z",
        "renewal_count": 0,
        "epoch": 1,
        "claim_reason": null,
    })
}

#[tokio::test]
async fn cas_f707_peer_claims_send_the_canonical_id() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!(
            "/api/agents/tasks/{}/claim",
            crate::cloud::peer_claims::claim_key(REPO, "cas-9")
        )))
        .and(body_partial_json(json!({
            PROJECT_SCOPE_KEY: REPO,
            // The holder names this machine as discovery does (cas-f707).
            "reason": serde_json::to_string(&crate::cloud::peer_claims::ClaimHolder::new(
                crate::cloud::peer_claims::ClaimKind::Task,
                "alpha-sup",
                REPO,
            ))
            .unwrap(),
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "result": "claimed",
            "lock": lock_json("cas-9"),
        })))
        .expect(1)
        .mount(&server)
        .await;

    let temp = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(temp.path()).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&cas_root, REPO).unwrap();
    let endpoint = server.uri();
    let config = CloudConfig {
        endpoint,
        token: Some("test-token".to_string()),
        ..Default::default()
    };
    config.save_to_cas_dir(&cas_root).unwrap();
    let outcome = tokio::task::spawn_blocking(move || {
        let claims = crate::cloud::peer_claims::PeerClaims::for_project(&cas_root)
            .expect("logged-in project with an identity");
        claims.acquire(
            "cas-9",
            crate::cloud::peer_claims::ClaimKind::Task,
            "sup-1",
            "alpha-sup",
            600,
            &|_| false,
        )
    })
    .await
    .unwrap();
    assert_eq!(outcome, crate::cloud::peer_claims::Acquire::Claimed);
    server.verify().await;
}
