//! `memory_lifecycle_regressions` tests that need nothing from the `cas` application.

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::ErrorCode;
use serde_json::{Value, json};
use crate::CasService;
use crate::types::Entry;
use crate::test_fixtures::memory_lifecycle_regressions::*;

#[tokio::test]
async fn cas_e29c_search_provenance_never_exposes_unknown_birth_as_a_date() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_dir, service, store, _queue) = service(false);
    let entry: Entry = serde_json::from_value(json!({
        "id":"unknown-fold0123456789ab", "content":"unique sentinel probe"
    }))
    .unwrap();
    store.add(&entry).unwrap();
    service
        .inner
        .open_search_index()
        .unwrap()
        .index_entry(&entry)
        .unwrap();
    let result = service.search(Parameters(serde_json::from_value(json!({
        "action":"search", "query":"sentinel probe", "doc_type":"entry", "provenance_version":1
    })).unwrap())).await.unwrap();
    let text = result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    let payload: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(payload["hits"][0]["id"], entry.id);
    assert!(
        payload["hits"][0]["provenance"]["freshness"]["created_at"].is_null(),
        "{text}"
    );
    assert!(!text.contains("0001-01-01"), "{text}");
}

fn register_policy_supervisor(service: &CasService) {
    let core = &service.inner;
    let mut agent = crate::types::Agent::new("policy-supervisor".into(), "supervisor".into());
    agent.role = crate::types::AgentRole::Supervisor;
    core.open_agent_store().unwrap().register(&agent).unwrap();
    core.bind_agent_identity(
        agent.id,
        crate::server::AgentIdentitySource::ServerInternal,
    )
    .unwrap();
}

async fn rule_request(
    service: &CasService,
    value: Value,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    service
        .rule(Parameters(serde_json::from_value(value).unwrap()))
        .await
}

#[tokio::test]
async fn tracked_rule_deletions_wait_for_keep_or_retire() {
    use cas_types::{Rule, RuleStatus};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (dir, service) = policy_service();
    register_policy_supervisor(&service);
    let git = |args: &[&str]| {
        let result = crate::bounded_process::Command::new("git")
            .current_dir(dir.path())
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    std::fs::write(
        dir.path().join(".cas/config.toml"),
        "[project]\ncanonical_id='policy-fixture'\n",
    )
    .unwrap();
    let store = service.inner.open_rule_store().unwrap();
    for id in ["rule-keep", "rule-retire", "rule-generated"] {
        let mut rule = Rule::new(id.into(), "Current policy".into());
        rule.status = RuleStatus::Proven;
        rule.helpful_count = 3;
        store.add(&rule).unwrap();
    }
    rule_request(&service, json!({"action": "sync"}))
        .await
        .unwrap();
    let keep = ".claude/rules/cas/rule-keep.md";
    let retire = ".claude/rules/cas/rule-retire.md";
    let generated = dir.path().join(".claude/rules/cas/rule-generated.md");
    git(&["add", "-f", "--", keep, retire]);
    git(&["commit", "-qm", "Track rule projections"]);
    let before_deletion = git(&["rev-parse", "HEAD"]);
    git(&["rm", "-q", "--", keep]);
    std::fs::remove_file(dir.path().join(retire)).unwrap();
    std::fs::remove_file(&generated).unwrap();

    let drift = rule_request(&service, json!({"action": "drift"}))
        .await
        .unwrap()
        .structured_content
        .unwrap();
    let deletions = &drift["pending_deletions"];
    assert_eq!(deletions["rule-keep"]["path"], keep);
    assert_eq!(deletions["rule-keep"]["revision"], before_deletion);
    assert_eq!(deletions["rule-keep"]["location"], "index");
    assert_eq!(deletions["rule-retire"]["location"], "worktree");
    assert!(deletions.get("rule-generated").is_none());
    assert!(!generated.exists());
    let store_rows = drift["snapshot"]["rules"].as_array().unwrap();
    assert!(store_rows.iter().all(|row| row["status"] == "proven"));
    git(&["commit", "-qm", "Remove tracked retirement projection", "--", retire]);
    let retirement_revision = git(&["rev-parse", "HEAD"]);
    rule_request(&service, json!({"action": "sync"}))
        .await
        .unwrap();
    assert!(generated.is_file());
    assert!(!dir.path().join(keep).exists());
    assert!(!dir.path().join(retire).exists());
    assert_eq!(store.get("rule-keep").unwrap().status, RuleStatus::Proven);
    assert_eq!(store.get("rule-retire").unwrap().status, RuleStatus::Proven);

    let decision = |id, decision, approval| {
        json!({
            "action": "reconcile", "id": id, "decision": decision, "approval_notification_id": approval,
        })
    };
    assert_eq!(
        rule_request(&service, decision("rule-retire", "retire", None))
            .await
            .unwrap_err()
            .code,
        ErrorCode::INVALID_PARAMS
    );
    let keep_approval = policy_operator_message(dir.path(), &format!("keep rule-keep {before_deletion}"));
    rule_request(&service, decision("rule-keep", "keep", Some(keep_approval)))
        .await
        .unwrap();
    git(&["commit", "-qm", "Remove tracked keep projection"]);
    std::fs::remove_file(dir.path().join(keep)).unwrap();
    let retirement = policy_operator_message(dir.path(), &format!("retire rule-retire {retirement_revision}"));
    rule_request(
        &service,
        decision("rule-retire", "retire", Some(retirement)),
    )
    .await
    .unwrap();
    rule_request(&service, json!({"action": "sync"}))
        .await
        .unwrap();
    assert!(dir.path().join(keep).is_file());
    assert_eq!(store.get("rule-keep").unwrap().status, RuleStatus::Proven);
    assert!(!dir.path().join(retire).exists());
    let history = store.list_versions("rule-retire").unwrap();
    assert_eq!(history[0].status, RuleStatus::Retired);
    let audit: Value = serde_json::from_str(&history[0].change_note).unwrap();
    assert_eq!(audit["deletion"]["revision"], retirement_revision);
    assert_eq!(audit["approval"]["notification_id"], retirement);
}

#[tokio::test]
async fn relayed_hard_rule_approval_requires_verified_verbatim_source() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (dir, service) = policy_service();
    register_policy_supervisor(&service);
    let store = service.inner.open_rule_store().unwrap();
    let words = "Review prompt changes in pull requests.";
    let verified = policy_operator_message(dir.path(), words);
    let queue = crate::store::open_prompt_queue_store(&dir.path().join(".cas")).unwrap();
    let spoofed = queue
        .enqueue("commander:Operator@Phone", "supervisor", words)
        .unwrap();
    let create = |quote, approval| {
        json!({
            "action": "create", "content": format!("HARD RULE: {quote}"), "stakeholder": "Operator",
            "stakeholder_quote": quote, "stakeholder_scope": "Prompt changes",
            "review_after": "2100-01-01T00:00:00Z", "approval_notification_id": approval,
        })
    };
    for (quote, approval) in [
        (words, None),
        (words, Some(spoofed)),
        ("Use pull requests.", Some(verified)),
    ] {
        let error = rule_request(&service, create(quote, approval))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert!(store.list().unwrap().is_empty());
    }
    rule_request(&service, create(words, Some(verified)))
        .await
        .unwrap();
    let rule = store.list().unwrap().pop().unwrap();
    assert!(rule.is_operator_hard_rule());
    let initial = store.list_versions(&rule.id).unwrap();
    let snapshot: cas_types::Rule = serde_json::from_str(&initial[0].snapshot_json).unwrap();
    let attribution = snapshot.stakeholder.unwrap();
    assert_eq!(attribution.quote, words);
    assert_eq!(attribution.approval.unwrap().notification_id, verified);

    let revised_words = "Review configuration changes in pull requests.";
    let update = |approval| {
        json!({
            "action": "update", "id": rule.id, "content": format!("HARD RULE: {revised_words}"),
            "stakeholder_quote": revised_words, "stakeholder_scope": "Configuration changes", "approval_notification_id": approval,
        })
    };
    assert_eq!(
        rule_request(&service, update(Some(verified)))
            .await
            .unwrap_err()
            .code,
        ErrorCode::INVALID_PARAMS
    );
    assert_eq!(store.list_versions(&rule.id).unwrap().len(), initial.len());
    let revised = policy_operator_message(dir.path(), revised_words);
    rule_request(&service, update(Some(revised))).await.unwrap();
    let saved = store.get(&rule.id).unwrap().stakeholder.unwrap();
    assert_eq!(saved.quote, revised_words);
    assert_eq!(saved.approval.unwrap().notification_id, revised);
}

#[tokio::test]
async fn rule_drift_reports_generated_and_peer_status_without_mutating_policy() {
    use cas_types::{Rule, RuleStatus};
    let (dir, service) = policy_service();
    let rules = service.inner.open_rule_store().unwrap();
    for id in ["rule-177", "rule-183", "rule-192"] {
        let mut rule = Rule::new(id.into(), "Current stakeholder instruction".into());
        rule.status = RuleStatus::Proven;
        rule.helpful_count = 3;
        rules.add(&rule).unwrap();
    }
    service.inner.sync_rules().unwrap();
    let generated = dir.path().join(".claude/rules/cas/rule-177.md");
    std::fs::write(&generated, "Stale broad gate").unwrap();
    let peer = json!({
        "machine": "soundwave", "project": "policy-fixture", "captured_at": "2026-11-03T12:00:00Z",
        "cloud": {"auto_sync": true, "pull_on_start": true, "interval_secs": 60},
        "rules": rules.list().unwrap().into_iter().map(|mut r| {
            if r.id != "rule-177" { r.status = RuleStatus::Retired; }
            r
        }).collect::<Vec<_>>()
    });
    // Bind fixture project identity for cross-machine snapshots.
    std::fs::write(
        dir.path().join(".cas/config.toml"),
        "[project]\ncanonical_id='policy-fixture'\n",
    )
    .unwrap();
    let result = service
        .rule(Parameters(
            serde_json::from_value(json!({
                "action": "drift", "peer_snapshot": peer.to_string()
            }))
            .unwrap(),
        ))
        .await
        .expect("report-only drift action must be available");
    assert_eq!(result.is_error, Some(false));
    let report = result
        .content
        .iter()
        .filter_map(|c| c.as_text())
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for finding in [
        "rule-177",
        "generated",
        "rule-183",
        "rule-192",
        "proven",
        "retired",
        "cloud",
        "soundwave",
    ] {
        assert!(report.contains(finding), "missing {finding}: {report}");
    }
    // pin: A report-only check must preserve the stale generated file byte for byte.
    assert_eq!(
        std::fs::read_to_string(&generated).unwrap(),
        "Stale broad gate"
    );
    assert!(
        rules
            .list()
            .unwrap()
            .iter()
            .all(|r| r.status == RuleStatus::Proven)
    );
    assert!(
        result.structured_content.is_some(),
        "the local snapshot must be exportable for a peer check"
    );
    let snapshot = &result.structured_content.as_ref().unwrap()["snapshot"];
    assert!(
        snapshot["cloud"].is_null(),
        "missing [cloud] must stay visible in the export"
    );
    let mut wrong_project = peer;
    wrong_project["project"] = json!("another-project");
    let rejected = service
        .rule(Parameters(
            serde_json::from_value(
                json!({"action": "drift", "peer_snapshot": wrong_project.to_string()}),
            )
            .unwrap(),
        ))
        .await;
    assert!(
        rejected.is_err(),
        "a different project's policy must not be compared as a peer"
    );
    std::fs::write(dir.path().join(".cas/config.toml"), "[project]\ncanonical_id='policy-fixture'\n[cloud]\nauto_sync=true\npull_on_start=true\ninterval_secs=60\n").unwrap();
    let fresh = service
        .rule(Parameters(
            serde_json::from_value(json!({"action": "drift"})).unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(
        fresh.structured_content.unwrap()["snapshot"]["cloud"]["auto_sync"],
        true,
        "the check must read current source config even when the MCP server cached older settings"
    );
}
