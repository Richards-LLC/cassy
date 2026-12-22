//! Verification read and refusal contracts through the current MCP dispatcher.

use std::path::PathBuf;

use cas::mcp::{CasCore, CasService};
use cas::store::{init_cas_dir, open_agent_store, open_task_store_local, open_verification_store};
use cas::types::{
    Agent, AgentRole, Task, TaskStatus, Verification, VerificationProofBoundary, VerificationStatus,
};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ErrorCode};
use serde_json::{Value, json};

use crate::test_env_guard::TestEnvGuard;

struct Fixture {
    root: PathBuf,
    service: CasService,
}

impl Fixture {
    fn new(env: &mut TestEnvGuard) -> Self {
        let project = env.home().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let root = init_cas_dir(&project).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("XDG_CONFIG_HOME", env.home().join(".config"));
        let core = CasCore::with_daemon(root.clone(), None, None);
        #[cfg(feature = "mcp-proxy")]
        let service = CasService::new(core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let service = CasService::new(core);
        open_task_store_local(&root)
            .unwrap()
            .add(&Task::new(
                "cas-c034".to_string(),
                "Verification fixture".to_string(),
            ))
            .unwrap();
        Self { root, service }
    }

    fn as_agent(&self, agent_id: &str) -> Self {
        let core = CasCore::with_daemon(self.root.clone(), None, None);
        core.set_agent_id_for_testing(agent_id.to_string());
        #[cfg(feature = "mcp-proxy")]
        let service = CasService::new(core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let service = CasService::new(core);
        Self {
            root: self.root.clone(),
            service,
        }
    }

    async fn verification(&self, value: Value) -> Result<CallToolResult, rmcp::ErrorData> {
        self.service
            .verification(Parameters(serde_json::from_value(value).unwrap()))
            .await
    }
}

fn text(result: CallToolResult) -> String {
    assert_ne!(result.is_error, Some(true), "{result:?}");
    result
        .content
        .iter()
        .filter_map(|content| content.as_text().map(|text| text.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn verification_without_status_is_error_and_cannot_close_task() {
    let mut env = TestEnvGuard::temp_home();
    let fixture = Fixture::new(&mut env);
    let agents = open_agent_store(&fixture.root).unwrap();
    let mut supervisor = Agent::new("missing-status-supervisor".into(), "supervisor".into());
    supervisor.role = AgentRole::Supervisor;
    agents.register(&supervisor).unwrap();
    let owner = Agent::new("missing-status-owner".into(), "owner".into());
    agents.register(&owner).unwrap();
    let tasks = open_task_store_local(&fixture.root).unwrap();
    let mut task = tasks.get("cas-c034").unwrap();
    task.status = TaskStatus::InProgress;
    task.pending_verification = true;
    tasks.update(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &fixture.root,
        &task.id,
        &supervisor.id,
        &owner.id,
        &VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10),
        false,
    )
    .unwrap();
    let mut record = Verification::approved(
        "ver-missing-status".into(),
        task.id.clone(),
        "Partial synced record".into(),
    );
    record.provenance = cas::types::VerificationProvenance::SupervisorDirect;
    record.agent_id = Some(supervisor.id.clone());
    record.issuer_agent_id = Some(supervisor.id);
    record.dispatch_id = Some(dispatch.id);
    let mut payload = serde_json::to_value(record).unwrap();
    assert!(payload.as_object_mut().unwrap().remove("status").is_some());
    let imported: Verification = serde_json::from_value(payload).unwrap();
    assert_eq!(imported.status, VerificationStatus::Error);
    open_verification_store(&fixture.root)
        .unwrap()
        .add(&imported)
        .unwrap();

    let result = fixture.as_agent(&owner.id).service.task(Parameters(
        serde_json::from_value(json!({"action":"close", "id":task.id, "reason":"Partial synced record must not authorize close"})).unwrap(),
    )).await.unwrap();
    assert_eq!(result.is_error, Some(true), "{result:?}");
    let diagnostic = result
        .content
        .iter()
        .filter_map(|content| content.as_text().map(|text| text.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(diagnostic.contains("VERIFICATION"), "{diagnostic}");
    assert_ne!(tasks.get(&task.id).unwrap().status, TaskStatus::Closed);
}

#[tokio::test]
async fn verification_add_and_reads_preserve_all_statuses_issues_and_metadata() {
    let mut env = TestEnvGuard::temp_home();
    let fixture = Fixture::new(&mut env);
    let supervisor_id = "fixture-registered-supervisor";
    let mut supervisor = Agent::new(supervisor_id.to_string(), "fixture-supervisor".to_string());
    supervisor.role = AgentRole::Supervisor;
    open_agent_store(&fixture.root)
        .unwrap()
        .register(&supervisor)
        .unwrap();
    fixture
        .service
        .inner
        .set_agent_id_for_testing(supervisor_id.to_string());
    // A reproduced secondary-reach blocker rejects only with `impact: correctness`;
    // a payload without `impact` never rejects. The warning-only payload is the
    // clean approved round trip.
    for (index, (input_status, status, expected_status, first_severity, reproduced)) in [
        ("approved", VerificationStatus::Rejected, "rejected", "blocking", true),
        ("approved", VerificationStatus::Approved, "approved", "warning", true),
        ("rejected", VerificationStatus::Rejected, "rejected", "blocking", true),
        ("error", VerificationStatus::Error, "error", "blocking", true),
        ("skipped", VerificationStatus::Skipped, "skipped", "blocking", true),
        ("rejected", VerificationStatus::Approved, "approved", "blocking", false),
    ]
    .into_iter()
    .enumerate()
    {
        let task_id = format!("cas-c0{index:02}");
        let mut task = Task::new(
            task_id.clone(),
            "Notes-only verification fixture".to_string(),
        );
        task.status = TaskStatus::InProgress;
        open_task_store_local(&fixture.root)
            .unwrap()
            .add(&task)
            .unwrap();
        // This notes-only task has a real exact dispatch and registered supervisor.
        // No repository receipt is fabricated and no worker self-attestation is used.
        let dispatch = cas_store::create_verification_dispatch_bound(
            &fixture.root,
            &task_id,
            supervisor_id,
            supervisor_id,
            &VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        let mut finding = json!({"file": "src/main.rs", "line": 42, "severity": first_severity,
            "category": "missing_edge_case", "problem": "TODO comment found"});
        if reproduced {
            finding["triage"] = json!({"reach": "secondary", "repro": "grep TODO src/main.rs"});
        }
        if expected_status == "rejected" {
            finding["impact"] = json!("correctness");
        }
        let added = text(fixture.verification(json!({
            "action": "add", "task_id": task_id, "status": input_status,
            "coverage":r#"{"task goal":"findings"}"#, "summary": "Thorough review", "confidence": 0.95,
            "duration_ms": 1500, "files": "src/main.rs,src/lib.rs",
            "issues": json!([
                finding,
                {"file": "src/lib.rs", "severity": "warning", "category": "correctness", "problem": "Magic number detected"}
            ]).to_string(),
            "dispatch_id": dispatch.id,
        })).await.unwrap());
        let persisted = open_verification_store(&fixture.root)
            .unwrap()
            .get_latest_for_task(&task_id)
            .unwrap()
            .unwrap();
        assert!(persisted.id.starts_with("ver-") && persisted.id.len() > 4);
        assert!(added.contains(&persisted.id), "{added}");
        assert_eq!(persisted.dispatch_id.as_deref(), Some(dispatch.id.as_str()));
        assert_eq!(persisted.status, status);
        assert_eq!(persisted.confidence, Some(0.95));
        assert_eq!(persisted.duration_ms, Some(1500));
        assert_eq!(persisted.duration_source.as_deref(), Some("explicit"));
        assert_eq!(persisted.issues.len(), 2);
        assert_eq!(
            persisted.issues.iter().filter(|issue| issue.is_blocking()).count(),
            usize::from(first_severity == "blocking")
        );
        assert_eq!(
            persisted.blocking_count(),
            usize::from(reproduced && first_severity == "blocking")
        );
        if !reproduced {
            let followup_prefix = format!("{task_id}-");
            let followups: Vec<_> = open_task_store_local(&fixture.root)
                .unwrap()
                .list(None)
                .unwrap()
                .into_iter()
                .filter(|row| row.id.starts_with(&followup_prefix))
                .collect();
            assert_eq!(followups.len(), 1);
            let saved: Vec<Value> = followups[0]
                .description
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0]["line"].as_u64(), Some(42));
        }
        assert_eq!(persisted.files_reviewed, ["src/main.rs", "src/lib.rs"]);
        let shown = text(
            fixture
                .verification(json!({"action": "show", "id": persisted.id}))
                .await
                .unwrap(),
        );
        for expected in [
            persisted.id.as_str(),
            "Thorough review",
            "Confidence: 95%",
            "Duration: 1500ms",
            "Files Reviewed (2)",
            "src/lib.rs",
            "src/main.rs:42",
            "TODO comment found",
            "Magic number detected",
        ] {
            assert!(shown.contains(expected), "missing {expected:?}: {shown}");
        }
        assert!(shown.contains(&format!("Task: {task_id}")), "{shown}");
        assert!(
            shown.contains(&format!("Status: {expected_status}")),
            "{shown}"
        );
    }
}

#[tokio::test]
async fn verification_list_and_latest_distinguish_empty_history_and_ordered_verdicts() {
    let mut env = TestEnvGuard::temp_home();
    let fixture = Fixture::new(&mut env);
    let empty = text(
        fixture
            .verification(json!({"action": "latest", "task_id": "cas-c034"}))
            .await
            .unwrap(),
    );
    assert_eq!(empty, "No verifications found for task cas-c034");
    let empty_list = text(
        fixture
            .verification(json!({"action": "list", "task_id": "cas-c034"}))
            .await
            .unwrap(),
    );
    assert_eq!(empty_list, "No verifications for task cas-c034");
    let store = open_verification_store(&fixture.root).unwrap();
    let mut approved = Verification::approved(
        "ver-newer".to_string(),
        "cas-c034".to_string(),
        "Issues fixed".to_string(),
    );
    approved.created_at = "2020-01-03T00:00:00Z".parse().unwrap();
    let mut rejected = Verification::new("ver-older".to_string(), "cas-c034".to_string());
    rejected.status = VerificationStatus::Rejected;
    rejected.summary = "Issues found".to_string();
    rejected.created_at = "2020-01-02T00:00:00Z".parse().unwrap();
    // Insert newest first so ordering cannot accidentally follow insertion order.
    store.add(&approved).unwrap();
    store.add(&rejected).unwrap();
    store
        .add(&Verification::new(
            "ver-other".to_string(),
            "cas-ffff".to_string(),
        ))
        .unwrap();

    let listed = text(
        fixture
            .verification(json!({"action": "list", "task_id": "cas-c034"}))
            .await
            .unwrap(),
    );
    let latest = text(
        fixture
            .verification(json!({"action": "latest", "task_id": "cas-c034"}))
            .await
            .unwrap(),
    );

    assert!(listed.contains("2 total"), "{listed}");
    assert!(
        listed.find("ver-newer").unwrap() < listed.find("ver-older").unwrap(),
        "{listed}"
    );
    assert!(!listed.contains("ver-other"), "{listed}");
    for expected in ["ID: ver-newer", "Status: approved", "Summary: Issues fixed"] {
        assert!(latest.contains(expected), "{latest}");
    }
    assert!(!latest.contains("ver-older"));
    assert_eq!(store.get_for_task("cas-c034").unwrap().len(), 2);
}

#[tokio::test]
async fn verification_refuses_missing_rows_and_invalid_status_without_writing() {
    let mut env = TestEnvGuard::temp_home();
    let fixture = Fixture::new(&mut env);
    for (request, diagnostic) in [
        (
            json!({"action": "add", "task_id": "cas-ffff", "status": "approved", "summary": "Must not write"}),
            "Task not found",
        ),
        (
            json!({"action": "show", "id": "ver-nonexistent"}),
            "Verification not found",
        ),
        (
            json!({"action": "add", "task_id": "cas-c034", "status": "invalid_status", "summary": "Must not write"}),
            "Invalid verification status",
        ),
        (
            json!({"action": "add", "task_id": "cas-c034", "status": "pending", "summary": "Must not write"}),
            "Invalid verification status",
        ),
        (
            json!({"action": "add", "task_id": "cas-c034", "status": "supervisor_call", "summary": " "}),
            "requires the question",
        ),
    ] {
        let error = fixture
            .verification(request)
            .await
            .expect_err("invalid request must fail");
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        assert!(error.message.contains(diagnostic), "{error:?}");
    }
    let store = open_verification_store(&fixture.root).unwrap();
    assert!(store.get_for_task("cas-c034").unwrap().is_empty());
    assert!(store.get_for_task("cas-ffff").unwrap().is_empty());
    assert!(
        cas_store::get_latest_verification_dispatch(&fixture.root, "cas-c034")
            .unwrap()
            .is_none()
    );
}

/// A question is durable review evidence, but does not reject the delivery or
/// spend the dispatch. The supervisor answers with a verdict on that same id.
#[tokio::test]
async fn supervisor_call_can_be_answered_on_the_same_dispatch() {
    let mut env = TestEnvGuard::temp_home();
    let fixture = Fixture::new(&mut env);
    let agents = open_agent_store(&fixture.root).unwrap();
    let supervisor_id = "question-supervisor";
    let mut supervisor = Agent::new(supervisor_id.into(), supervisor_id.into());
    supervisor.role = AgentRole::Supervisor;
    agents.register(&supervisor).unwrap();
    for (index, mode) in ["supervisor", "capability", "handoff"]
        .into_iter()
        .enumerate()
    {
        let task_id = format!("cas-question-{index}");
        let mut task = Task::new(task_id.clone(), "Question during review".into());
        task.status = TaskStatus::InProgress;
        task.pending_verification = true;
        open_task_store_local(&fixture.root)
            .unwrap()
            .add(&task)
            .unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &fixture.root,
            &task_id,
            supervisor_id,
            supervisor_id,
            &VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        let mut capability = None;
        let caller = if mode == "supervisor" {
            supervisor_id.to_string()
        } else {
            let child_id = format!("question-verifier-{index}");
            agents
                .register(&Agent::new_sub_agent(
                    child_id.clone(),
                    "task-verifier".into(),
                    supervisor_id.into(),
                ))
                .unwrap();
            if mode == "capability" {
                let issued =
                    cas_store::issue_verifier_capability(&fixture.root, &task_id, supervisor_id)
                        .unwrap();
                cas_store::bind_verifier_capability(&fixture.root, &issued.token, &child_id)
                    .unwrap();
                cas_store::claim_verification_dispatch(
                    &fixture.root,
                    &task_id,
                    supervisor_id,
                    &child_id,
                    &issued.capability.id,
                )
                .unwrap();
                capability = Some(issued.token);
            } else {
                cas_store::issue_server_verifier_handoff(
                    &fixture.root,
                    &task_id,
                    &dispatch.id,
                    supervisor_id,
                    &format!("question-tool-{index}"),
                )
                .unwrap();
                cas_store::bind_server_verifier_handoff(&fixture.root, supervisor_id, &child_id)
                    .unwrap();
            }
            child_id
        };
        let question_caller = fixture.as_agent(&caller);
        // Model queue wait separately from child review time without sleeping.
        let dispatched_at = chrono::Utc::now() - chrono::Duration::seconds(60);
        let started_at = if mode == "supervisor" {
            dispatched_at
        } else {
            dispatched_at + chrono::Duration::seconds(40)
        };
        let conn = rusqlite::Connection::open(fixture.root.join("cas.db")).unwrap();
        conn.execute(
            "UPDATE verification_dispatches SET requested_at = ?2 WHERE id = ?1",
            rusqlite::params![dispatch.id, dispatched_at.to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "UPDATE verification_capabilities SET bound_at = ?2 WHERE dispatch_id = ?1",
            rusqlite::params![dispatch.id, started_at.to_rfc3339()],
        )
        .unwrap();
        let question = "Does the recorded scope split cover the unexercised Accounts row?";
        text(question_caller.verification(json!({
            "action":"add", "task_id":task_id, "dispatch_id":dispatch.id,
            "status":"supervisor_call", "summary":question, "verifier_capability":capability,
        })).await.expect("a scope question is accepted"));
        let history = open_verification_store(&fixture.root).unwrap();
        let call = history.get_latest_for_task(&task_id).unwrap().unwrap();
        assert_eq!(call.status.to_string(), "supervisor_call");
        assert_eq!(call.summary, question);
        let timing_source = if mode == "supervisor" {
            "dispatch_elapsed_fallback"
        } else {
            "capability_bound_to_consumed"
        };
        assert_eq!(call.duration_source.as_deref(), Some(timing_source));
        assert_eq!(call.capability_id.is_none(), mode == "supervisor");
        assert_eq!(
            call.duration_ms,
            Some((call.created_at - started_at).num_milliseconds() as u64),
            "{mode}: omitted duration must use the persisted review start, excluding child queue wait"
        );
        if mode != "supervisor" {
            let (bound_at, consumed_at): (String, String) = conn
                .query_row(
                    "SELECT bound_at, consumed_at FROM verification_capabilities WHERE dispatch_id = ?1",
                    [&dispatch.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(bound_at, started_at.to_rfc3339());
            assert!(
                chrono::DateTime::parse_from_rfc3339(&consumed_at).unwrap() >= started_at,
                "{mode}: consumed authority must retain both timing boundaries"
            );
            assert_eq!(
                call.created_at,
                chrono::DateTime::parse_from_rfc3339(&consumed_at).unwrap(),
                "child duration ends at the persisted consume time"
            );
        }
        let shown = text(
            question_caller
                .verification(json!({"action":"show", "id":call.id}))
                .await
                .unwrap(),
        );
        assert!(
            shown.contains(question) && shown.contains(&dispatch.id),
            "question stays attached to the proof: {shown}"
        );
        assert!(shown.contains(&format!("Duration source: {timing_source}")));
        assert!(
            open_task_store_local(&fixture.root)
                .unwrap()
                .get(&task_id)
                .unwrap()
                .pending_verification
        );
        let waiting = cas_store::get_verification_dispatch(&fixture.root, &dispatch.id).unwrap();
        assert!(matches!(
            waiting.state,
            cas::types::VerificationDispatchState::Pending
                | cas::types::VerificationDispatchState::Claimed
        ));
        assert!(
            cas_store::quality_events_between(&fixture.root, None, None)
                .unwrap()
                .iter()
                .all(|event| event.task_id.as_deref() != Some(task_id.as_str())),
            "a question ran no check"
        );

        // A worker cannot turn the question into an approval.
        let worker_id = format!("question-worker-{index}");
        agents
            .register(&Agent::new(worker_id.clone(), worker_id.clone()))
            .unwrap();
        let worker = fixture.as_agent(&worker_id);
        assert!(
            worker
                .verification(json!({
                    "action":"add", "task_id":task_id, "dispatch_id":dispatch.id,
                    "status":"approved", "summary":"unauthorized answer",
                }))
                .await
                .is_err()
        );

        let supervisor = fixture.as_agent(supervisor_id);
        let final_status = if mode == "capability" {
            "rejected"
        } else {
            "approved"
        };
        let answer = json!({
            "action":"add", "task_id":task_id, "dispatch_id":dispatch.id,
            "status":final_status, "coverage":r#"{"task goal":"findings"}"#, "summary":"Scope decision recorded; final review completed.",
        });
        text(
            supervisor
                .verification(answer.clone())
                .await
                .expect("supervisor answers the existing dispatch"),
        );
        text(
            supervisor
                .verification(answer)
                .await
                .expect("lost-response retry is idempotent"),
        );
        assert_eq!(
            history.get(&call.id).unwrap().summary,
            question,
            "retain the original question"
        );
        let verdict = cas_store::get_verification_for_dispatch(&fixture.root, &dispatch.id)
            .unwrap()
            .unwrap();
        assert_eq!(verdict.status.to_string(), final_status);
        assert_eq!(
            verdict.duration_source.as_deref(),
            Some("dispatch_elapsed_fallback")
        );
        assert!(verdict.capability_id.is_none());
        assert_eq!(
            verdict.duration_ms,
            Some((verdict.created_at - dispatched_at).num_milliseconds() as u64),
            "direct answers use dispatch elapsed time and preserve it on retry"
        );
        // The JSON-backed ledger stores fractional minutes. Compare at the
        // measurement's millisecond precision, not floating-point bit equality.
        assert!(
            cas_store::quality_events_between(&fixture.root, None, None)
                .unwrap()
                .iter()
                .any(|event| event.task_id.as_deref() == Some(task_id.as_str())
                    && matches!(&event.payload, cas_store::QualityPayload::CheckRun {
                        minutes: Some(minutes), ..
                    } if (*minutes * 60_000.0).round() as u64 == verdict.duration_ms.unwrap())),
            "automatic duration must reach the verifier measurement ledger"
        );
        assert!(
            !open_task_store_local(&fixture.root)
                .unwrap()
                .get(&task_id)
                .unwrap()
                .pending_verification
        );
        let resolved = cas_store::get_verification_dispatch(&fixture.root, &dispatch.id).unwrap();
        assert_eq!(
            resolved.state,
            cas::types::VerificationDispatchState::Resolved
        );
        assert!(resolved.resolved_at.unwrap() >= verdict.created_at);
        assert!(
            supervisor
                .verification(json!({
                    "action":"add", "task_id":task_id, "dispatch_id":dispatch.id,
                    "status":if final_status == "approved" { "rejected" } else { "approved" },
                    "summary":"conflicting replay", "coverage":r#"{"task goal":"findings"}"#,
                }))
                .await
                .is_err(),
            "terminal verdict remains single use"
        );
    }
}

/// cas-beaf: a supervisor verdict must not close the dispatch under a running verifier.
#[tokio::test]
async fn supervisor_verdict_waits_for_a_running_verifier_and_the_late_rejection_is_recorded() {
    let mut env = TestEnvGuard::temp_home();
    let fixture = Fixture::new(&mut env);
    let agents = open_agent_store(&fixture.root).unwrap();
    let mut supervisor = Agent::new("running-supervisor".into(), "running-supervisor".into());
    supervisor.role = AgentRole::Supervisor;
    agents.register(&supervisor).unwrap();
    let mut task = Task::new("cas-running".into(), "Verifier still running".into());
    task.status = TaskStatus::InProgress;
    task.pending_verification = true;
    open_task_store_local(&fixture.root).unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &fixture.root, "cas-running", "running-supervisor", "running-supervisor",
        &VerificationProofBoundary::task(), chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    agents.register(&Agent::new_sub_agent("running-verifier".into(), "task-verifier".into(), "running-supervisor".into())).unwrap();
    let issued = cas_store::issue_verifier_capability(&fixture.root, "cas-running", "running-supervisor").unwrap();
    cas_store::bind_verifier_capability(&fixture.root, &issued.token, "running-verifier").unwrap();
    cas_store::claim_verification_dispatch(&fixture.root, "cas-running", "running-supervisor", "running-verifier", &issued.capability.id).unwrap();
    let early = fixture.as_agent("running-supervisor").verification(json!({
        "action":"add", "task_id":"cas-running", "dispatch_id":dispatch.id,
        "status":"approved", "summary":"supervisor approves early",
    })).await;
    assert!(early.is_err(), "a live verifier keeps the dispatch open");
    assert!(open_task_store_local(&fixture.root).unwrap().get("cas-running").unwrap().pending_verification);
    text(fixture.as_agent("running-verifier").verification(json!({
        "action":"add", "task_id":"cas-running", "dispatch_id":dispatch.id,
        "coverage":r#"{"task goal":"findings"}"#, "status":"rejected", "summary":"verifier rejects", "verifier_capability":issued.token,
        "issues":"[{\"file\":\"src/lib.rs\",\"category\":\"correctness\",\"impact\":\"correctness\",\"problem\":\"incomplete\",\"triage\":{\"reach\":\"secondary\",\"repro\":\"cargo test lib fails\"}}]",
    })).await.expect("the verifier's late verdict is recorded"));
    let latest = open_verification_store(&fixture.root).unwrap().get_latest_for_task("cas-running").unwrap().unwrap();
    assert_eq!(latest.status.to_string(), "rejected");
}

#[tokio::test]
async fn infrastructure_error_keeps_exact_dispatch_recoverable_cas_343d() {
    use cas_types::VerificationDispatchState;
    let mut env = TestEnvGuard::temp_home();
    let fixture = Fixture::new(&mut env);
    let agents = open_agent_store(&fixture.root).unwrap();
    let supervisor_id = "error-supervisor";
    let mut supervisor = Agent::new(supervisor_id.into(), supervisor_id.into());
    supervisor.role = AgentRole::Supervisor;
    agents.register(&supervisor).unwrap();
    let tasks = open_task_store_local(&fixture.root).unwrap();
    for mode in ["redispatch", "supervisor", "legacy_supervisor"] {
        let task_id = format!("cas-error-{mode}");
        let mut task = Task::new(task_id.clone(), "Review infrastructure failed".into());
        task.status = TaskStatus::InProgress;
        task.pending_verification = true;
        tasks.add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &fixture.root, &task_id, supervisor_id, supervisor_id,
            &VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let child_id = format!("error-verifier-{mode}");
        agents.register(&Agent::new_sub_agent(child_id.clone(), "task-verifier".into(), supervisor_id.into())).unwrap();
        cas_store::issue_server_verifier_handoff(&fixture.root, &task_id, &dispatch.id, supervisor_id, &format!("first-{mode}")).unwrap();
        cas_store::bind_server_verifier_handoff(&fixture.root, supervisor_id, &child_id).unwrap();
        text(fixture.as_agent(&child_id).verification(json!({
            "action":"add", "task_id":task_id, "dispatch_id":dispatch.id,
            "status":"error", "summary":"Sandbox namespace creation failed before evidence could be read",
        })).await.unwrap());
        let after = cas_store::get_verification_dispatch(&fixture.root, &dispatch.id).unwrap();
        assert_eq!(after.state, VerificationDispatchState::Pending);
        assert!(after.verifier_agent_id.is_none());
        assert!(after.capability_id.is_none());
        assert!(tasks.get(&task_id).unwrap().pending_verification);
        assert_eq!(tasks.get(&task_id).unwrap().status, TaskStatus::InProgress);
        assert_eq!(open_verification_store(&fixture.root).unwrap().get_latest_for_task(&task_id).unwrap().unwrap().status, VerificationStatus::Error);
        assert!(fixture.as_agent(&child_id).verification(json!({
            "action":"add", "task_id":task_id, "dispatch_id":dispatch.id,
            "status":"approved", "summary":"Late verdict from failed child",
        })).await.is_err());
        let caller = if mode == "redispatch" {
            let next = format!("replacement-{mode}");
            agents.register(&Agent::new_sub_agent(next.clone(), "task-verifier".into(), supervisor_id.into())).unwrap();
            cas_store::issue_server_verifier_handoff(&fixture.root, &task_id, &dispatch.id, supervisor_id, &format!("second-{mode}")).unwrap();
            cas_store::bind_server_verifier_handoff(&fixture.root, supervisor_id, &next).unwrap();
            next
        } else {
            if mode == "legacy_supervisor" {
                // Replay the historical writer's incorrect terminal state.
                rusqlite::Connection::open(fixture.root.join("cas.db")).unwrap()
                    .execute("UPDATE verification_dispatches SET state='resolved',resolved_at=?2 WHERE id=?1",
                        rusqlite::params![dispatch.id, chrono::Utc::now().to_rfc3339()]).unwrap();
            }
            supervisor_id.to_string()
        };
        text(fixture.as_agent(&caller).verification(json!({
            "action":"add", "task_id":task_id, "dispatch_id":dispatch.id,
            "status":"approved", "summary":"Evidence reviewed after infrastructure recovery",
        })).await.unwrap());
        let final_dispatch = cas_store::get_verification_dispatch(&fixture.root, &dispatch.id).unwrap();
        assert_eq!(final_dispatch.id, dispatch.id);
        assert_eq!(final_dispatch.state, VerificationDispatchState::Resolved);
        assert!(!tasks.get(&task_id).unwrap().pending_verification);
        let history = open_verification_store(&fixture.root).unwrap().get_for_task(&task_id).unwrap();
        assert_eq!(history.len(), 2);
        assert!(history.iter().any(|v| v.status == VerificationStatus::Error));
        assert!(history.iter().any(|v| v.status == VerificationStatus::Approved));
    }
    // A code rejection still consumes the exact review permanently.
    let task_id = "cas-rejection-terminal";
    let mut task = Task::new(task_id.into(), "Code rejection".into());
    task.status = TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &fixture.root, task_id, supervisor_id, supervisor_id,
        &VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    text(fixture.as_agent(supervisor_id).verification(json!({
        "action":"add", "task_id":task_id, "dispatch_id":dispatch.id,
        "coverage":r#"{"task goal":"findings"}"#, "status":"rejected", "summary":"Code defect confirmed",
    })).await.unwrap());
    let error = fixture.as_agent(supervisor_id).verification(json!({
        "action":"add", "task_id":task_id, "dispatch_id":dispatch.id,
        "status":"approved", "summary":"Attempt to replace code rejection",
    })).await.unwrap_err();
    assert_eq!(cas::gates::codes_in(error.message.as_ref()), ["G-155"]);
    assert!(cas_store::issue_server_verifier_handoff(
        &fixture.root, task_id, &dispatch.id, supervisor_id, "rejected-retry",
    ).is_err());
    assert_eq!(cas_store::get_verification_dispatch(&fixture.root, &dispatch.id).unwrap().state,
        VerificationDispatchState::Resolved);
}
