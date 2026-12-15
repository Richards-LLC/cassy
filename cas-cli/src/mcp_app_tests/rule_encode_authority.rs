//! MCP tests from `crates/cas-mcp-server/src/tools/core/rules.rs` that need the `cas` application.

use cas_types::{Rule, RuleStatus};
use rmcp::handler::server::wrapper::Parameters;

use crate::mcp::tools::core::rules::test_fixtures::{
    cited_rule, cleanup_task, isolated_core, register_rule_author, update_rule,
};
use crate::mcp::tools::{IdRequest, RuleCreateRequest, VersionRequest};

/// cas-70a6: every encode-producing write uses the current caller's
/// authority, including edits to a previously operator-authorised rule.
#[tokio::test]
async fn encode_chores_require_operator_authority_for_every_write() {
    use crate::types::AgentRole::{Director, Standard, Supervisor, Worker};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (identity, role, factory, factory_env, allowed) in [
        ("worker", Some(Worker), true, false, false),
        ("supervisor", Some(Supervisor), true, false, false),
        ("director", Some(Director), false, false, false),
        ("factory agent", Some(Standard), true, false, false),
        ("factory environment", Some(Standard), false, true, false),
        ("unregistered", None, false, false, false),
        ("operator", Some(Standard), false, false, true),
    ] {
        if factory_env {
            env.set("CAS_FACTORY_MODE", "1");
        } else {
            env.remove("CAS_FACTORY_MODE");
        }
        for action in [
            "create",
            "update",
            "promote",
            "already proven",
            "helpful",
            "restore",
        ] {
            let (_temp, core) = isolated_core();
            if let Some(role) = role {
                register_rule_author(&core, role, factory);
            }
            let rules = core.open_rule_store().unwrap();
            let mut rule = Rule::new("rule-mechanical".into(), "Check parser grammar".into());
            rule.tags = vec!["enforceable:test".into()];
            rule.source_ids = vec!["incident-one".into()];
            // Stored authority never delegates permission to the next writer.
            rule.authorize_operator_hard_rule("operator:previous-author");
            if action == "already proven" {
                rule.status = RuleStatus::Proven;
            }
            if action != "create" {
                rules.add(&rule).unwrap();
            }
            let result = match action {
                "create" => {
                    core.cas_rule_create(Parameters(RuleCreateRequest {
                        approval_notification_id: None,
                        stakeholder: None,
                        stakeholder_quote: None,
                        stakeholder_scope: None,
                        review_after: None,
                        scope: "project".into(),
                        content: rule.content.clone(),
                        paths: None,
                        tags: Some("enforceable:test".into()),
                        source_ids: Some("incident-one".into()),
                        auto_approve_tools: None,
                        auto_approve_paths: None,
                    }))
                    .await
                }
                "update" => {
                    core.cas_rule_update(Parameters(update_rule(
                        &rule.id,
                        Some("enforceable:test"),
                        None,
                    )))
                    .await
                }
                "promote" | "already proven" => {
                    core.cas_rule_promote(
                        rule.id.clone(),
                        Some("reviewed mechanism".into()),
                        None,
                    )
                    .await
                }
                "helpful" => {
                    core.cas_rule_helpful(Parameters(IdRequest {
                        id: rule.id.clone(),
                    }))
                    .await
                }
                "restore" => {
                    core.cas_rule_restore(Parameters(VersionRequest {
                        id: rule.id.clone(),
                        version: Some(1),
                        version_id: None,
                        changed_by: None,
                        change_note: Some("restore mechanism".into()),
                    }))
                    .await
                }
                _ => unreachable!(),
            }
            .unwrap();
            let text = result
                .content
                .iter()
                .filter_map(|content| content.as_text())
                .map(|text| text.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let tasks = core.open_task_store().unwrap().list(None).unwrap();
            assert_eq!(
                tasks.len(),
                usize::from(allowed),
                "{identity}/{action}: {text}"
            );
            if allowed {
                assert!(text.contains("encode chore"), "{identity}/{action}: {text}");
            } else {
                assert!(
                    text.contains("no encode chore created"),
                    "{identity}/{action}: {text}"
                );
                assert!(
                    text.contains("rule action=update"),
                    "operator command missing: {text}"
                );
            }
        }
    }
}

/// cas-56266: daemon maintenance files one cleanup task when a stakeholder
/// rule's review_after passes, and repeated sweeps reuse it.
#[test]
fn expired_review_after_files_its_cleanup_task_once_cas_56266() {
    let (temp, core) = isolated_core();
    cited_rule(&core, temp.path(), "rule-904");
    let store = core.open_rule_store().unwrap();
    let mut rule = store.get("rule-904").unwrap();
    rule.review_after = Some(chrono::Utc::now() - chrono::Duration::days(1));
    store.update(&rule).unwrap();
    let config = cas_factory_ops::daemon::DaemonConfig {
        cas_root: core.cas_root.clone(),
        process_observations: false,
        consolidate_memories: false,
        auto_prune: false,
        apply_decay: false,
        update_entity_summaries: false,
        index_code: false,
        index_bm25: false,
        agent_purge_age_hours: 0,
        ..cas_factory_ops::daemon::DaemonConfig::default()
    };
    for _ in 0..2 {
        cas_factory_ops::daemon::run_maintenance(&config).unwrap();
    }
    let listed = cleanup_task(temp.path(), &core, "rule-904");
    assert!(listed.contains("src/sms.rs:1") && listed.contains("tests/sms.rs:1"), "{listed}");
}
