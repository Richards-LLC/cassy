//! `recovery_guidance` tests that need nothing from the `cas` application.

use rmcp::handler::server::wrapper::Parameters;
use crate::tools::service::recovery_guidance_tests::{HARNESSES, service, task, text};
use crate::test_env_guard::TestEnvGuard;

#[tokio::test]
async fn recovery_guidance_start_success_and_delegation_four_harnesses() {
    let mut env = TestEnvGuard::temp_home();
    for (harness, prefix) in HARNESSES {
        env.set("CAS_AGENT_ROLE", "worker");
        env.set("CAS_FACTORY_WORKER_CLI", harness);
        let (_dir, service) = service(harness, crate::types::AgentRole::Worker);
        task(&service, "cas-recovery", crate::types::TaskType::Task);
        let result = service
            .task(Parameters(
                serde_json::from_value(
                    // a8fed56db defaults to a bounded receipt. Full workflow
                    // guidance remains available through explicit full start.
                    serde_json::json!({"action": "start", "id": "cas-recovery", "brief": false}),
                )
                .unwrap(),
            ))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        let output = text(result);
        for tool in ["search", "task", "memory"] {
            assert!(
                output.contains(&format!("{prefix}{tool}")),
                "{harness}/{tool}: {output}"
            );
        }
        assert!(
            output.contains("literal mcp__cas__task must stay"),
            "{output}"
        );

        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_FACTORY_SUPERVISOR_CLI", harness);
        env.set("CAS_FACTORY_WORKER_CLI", "claude");
        let (_dir, service) = self::service(harness, crate::types::AgentRole::Supervisor);
        task(&service, "cas-refusal", crate::types::TaskType::Task);
        let error = service
            .task(Parameters(
                serde_json::from_value(serde_json::json!({"action": "start", "id": "cas-refusal"}))
                    .unwrap(),
            ))
            .await
            .unwrap_err();
    }
}

#[tokio::test]
async fn recovery_guidance_gate_decision_four_harnesses() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_WORKER_CLI", "claude");
    for (harness, prefix) in HARNESSES {
        env.set("CAS_FACTORY_SUPERVISOR_CLI", harness);
        let (_dir, service) = service(harness, crate::types::AgentRole::Supervisor);
        task(&service, "cas-decision", crate::types::TaskType::Gate);
        let result = service
            .task(Parameters(
                serde_json::from_value(
                    serde_json::json!({"action": "close", "id": "cas-decision"}),
                )
                .unwrap(),
            ))
            .await;
        let output = match result {
            Ok(result) => text(result),
            Err(error) => error.message.to_string(),
        };
        assert!(output.contains("GATE CLOSE REJECTED"), "{output}");
        assert!(
            output.contains(&format!("{prefix}task action=notes")),
            "{output}"
        );
        assert_eq!(
            service
                .inner
                .open_task_store()
                .unwrap()
                .get("cas-decision")
                .unwrap()
                .status,
            crate::types::TaskStatus::Open
        );
    }
}
