// Drives `cas_factory_runtime::factory::director::events` through hosts only this application installs.

use crate::ui::factory::director::DirectorData;
use crate::ui::factory::director::integration;
use crate::ui::factory::director::events::*;
use crate::ui::factory::director::events::tests::*;
use cas_store::{AgentStore, EventStore, PromptQueueStore, TaskStore};
use cas_types::{Agent, AgentRole, QaVerdict, Task, TaskStatus, TaskTerminalOutcome};
use crate::ui::factory::director::data::DirectorStores;

#[test]
fn cas_521d_failed_qa_reviewer_is_not_paged_between_rounds() {
    use crate::test_env_guard::TestEnvGuard;
    use cas_store::{NewQaPass, open_qa_pass, claim_qa_pass, resolve_qa_pass};

    let _env = TestEnvGuard::with_vars(&[("CAS_FACTORY_SESSION", "qa-between-rounds")]);
    let temp_dir = tempfile::tempdir().unwrap();
    std::fs::write(temp_dir.path().join("config.toml"), "[qa]\nmax_rounds = 2\n").unwrap();
    let stores = DirectorStores::open(temp_dir.path()).unwrap();
    stores.task_store.init().unwrap();
    stores.agent_store.init().unwrap();
    stores.event_store.init().unwrap();

    let now = chrono::Utc::now();
    let mut reviewer = Agent::new_with_role(
        "reviewer-session".into(),
        "reviewer-worker".into(),
        AgentRole::Worker,
    );
    reviewer.factory_session = Some("qa-between-rounds".into());
    reviewer.registered_at = now - chrono::Duration::minutes(5);
    reviewer.last_heartbeat = now - chrono::Duration::minutes(5);
    stores.agent_store.register(&reviewer).unwrap();

    let mut delivery = Task::new("cas-521d-delivery".into(), "Awaiting a fix round".into());
    delivery.status = TaskStatus::AwaitingMerge;
    delivery.assignee = Some("implementer-session".into());
    stores.task_store.add(&delivery).unwrap();
    let head = "a".repeat(40);
    let pass = open_qa_pass(
        temp_dir.path(),
        &NewQaPass {
            task_id: &delivery.id,
            implementer_agent_id: "implementer-session",
            branch: "factory/implementer",
            bound_head: &head,
            deadline_at: now + chrono::Duration::hours(1),
            max_rounds: 3,
        },
        now,
    )
    .unwrap();
    let pass_id = match pass {
        cas_store::QaPassOpen::Dispatched(pass) => pass.id,
        other => panic!("first QA round should dispatch: {other:?}"),
    };
    // qa_caller_identity supplies the registered name to qa_record.
    claim_qa_pass(temp_dir.path(), &delivery.id, &reviewer.name, now).unwrap();
    let rejected = resolve_qa_pass(
        temp_dir.path(),
        &delivery.id,
        &reviewer.name,
        QaVerdict::Rejected,
        "fix needed",
        None,
        "/tmp/LEDGER.md",
        now,
    )
    .unwrap();

    let routed = integration::host().route_qa_rejection(temp_dir.path(), &rejected, &reviewer.name);
    let reopened = stores.task_store.get(&delivery.id).unwrap();
    assert_eq!(reopened.status, TaskStatus::Open, "{routed}");
    assert_eq!(reopened.assignee, delivery.assignee);

    let before = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
    let mut detector = DirectorEventDetector::new(
        vec!["reviewer-worker".into()],
        "supervisor".into(),
    );
    detector.initialize(&before);
    let base = std::time::Instant::now();
    for tick in 0..3 {
        let events = detector.detect_changes_at(
            &before,
            None,
            base + std::time::Duration::from_secs(tick * 2),
            now + chrono::Duration::seconds((tick * 2) as i64),
        );
        assert!(
            !events.iter().any(|event| matches!(event, DirectorEvent::WorkerIdle { .. })),
            "a reviewer between a rejected pass and the next round is not idle for assignment: {events:?}"
        );
    }

    let mut fixing = stores.task_store.get(&delivery.id).unwrap();
    fixing.status = TaskStatus::InProgress;
    stores.task_store.update(&fixing).unwrap();
    let fixing = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
    assert!(
        fixing.agents.iter().find(|agent| agent.id == reviewer.id)
            .unwrap().qa_reviewer_between_rounds
    );

    // Exhausting the configured limit must release the reviewer even while
    // the delivery remains non-terminal.
    std::fs::write(temp_dir.path().join("config.toml"), "[qa]\nmax_rounds = 1\n").unwrap();
    let exhausted = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
    assert!(
        !exhausted.agents.iter().find(|agent| agent.id == reviewer.id)
            .unwrap().qa_reviewer_between_rounds
    );
    std::fs::write(temp_dir.path().join("config.toml"), "[qa]\nmax_rounds = 2\n").unwrap();

    // The suppression is scoped to the interval between rounds. Once the
    // delivery is terminal, the former reviewer becomes an ordinary idle worker.
    let mut completed = stores.task_store.get(&delivery.id).unwrap();
    completed.status = TaskStatus::Closed;
    completed.closed_at = Some(now + chrono::Duration::seconds(10));
    completed.terminal_outcome = Some(TaskTerminalOutcome::Delivered);
    stores.task_store.update(&completed).unwrap();
    let after = DirectorData::load_with_stores(temp_dir.path(), None, false, Some(&stores)).unwrap();
    let first = detector.detect_changes_at(
        &after,
        None,
        base + std::time::Duration::from_secs(10),
        now + chrono::Duration::seconds(10),
    );
    let second = detector.detect_changes_at(
        &after,
        None,
        base + std::time::Duration::from_secs(12),
        now + chrono::Duration::seconds(12),
    );
    assert!(
        first.iter().chain(&second).any(|event| matches!(
            event,
            DirectorEvent::WorkerIdle { worker, .. } if worker == "reviewer-worker"
        )),
        "the reviewer must become eligible again when the delivery leaves the failed-round gap"
    );
    assert!(!pass_id.is_empty());
}
