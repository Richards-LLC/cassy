// Drives `cas_factory_runtime::factory::app::delivery_evidence` through hosts only this application installs.

use crate::ui::factory::director::SupervisorStallDetector;
use crate::ui::factory::app::delivery_evidence::tests::*;
use crate::ui::factory::app::delivery_evidence::*;
use chrono::Utc;
use crate::ui::factory::app::delivery_evidence::{CiStatusRequest, DeliveryContainmentCache, LaneCiCache, ParkedFacts, combine, evidence_delivery, evidence_hold, evidence_merged_close_blocked};
use crate::ui::factory::director::DirectorData;
use std::collections::HashMap;
use std::sync::Arc;

#[test]
fn cas_f439_contained_deliveries_await_worker_close() {
    use crate::ui::factory::director::{
        SupervisorActionableState, SupervisorStallTracker, supervisor_actionable_state_with_classifiers,
    };
    use crate::mcp::tools::core::task::lifecycle::close_ops::collect_epic_branch_statuses;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::TempDir::new().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Fixture"]);
    git(repo, &["config", "user.email", "fixture@example.test"]);
    std::fs::write(repo.join("app"), "base\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "base"]);
    git(repo, &["checkout", "-b", "factory/wa-cas-a"]);
    std::fs::write(repo.join("app"), "delivered\n").unwrap();
    git(repo, &["commit", "-am", "cas-a: delivery"]);
    let anchor = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-b", "epic/x", "main"]);
    std::fs::write(repo.join("other"), "epic work\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "other task"]);

    let mut facts = parked("cas-a", "wa", None);
    facts.anchor = Some(anchor.clone());
    let mut child = cas_types::Task::new("cas-a".into(), "delivery".into());
    child.status = cas_types::TaskStatus::AwaitingMerge;
    child.assignee = Some("wa".into());
    child.deliverables.parked_branch = facts.parked_branch.clone();
    child.deliverables.factory_branch_anchor = facts.anchor.clone();
    facts.record = Some(child.clone());
    let ci = LaneCiCache::default();
    let containment = DeliveryContainmentCache::default();
    ci.lock().unwrap().insert(("factory/wa-cas-a".into(), anchor.clone()), (std::time::Instant::now(), false));
    let classify = |facts: &ParkedFacts| {
        let request = CiStatusRequest::new(repo.into(), &HashMap::from([("cas-a".into(), facts.clone())]), &[], Arc::clone(&ci), Arc::clone(&containment)).unwrap();
        let git = request.run().git;
        let evidence = combine(&HashMap::from([("cas-a".into(), facts.clone())]), &git);
        let mut data = DirectorData {
            ready_tasks: Vec::new(), in_progress_tasks: Vec::new(), epic_tasks: Vec::new(),
            agents: Vec::new(), activity: Vec::new(), agent_id_to_name: HashMap::new(),
            changes: Vec::new(), git_loaded: false, reminders: Vec::new(),
            epic_closed_counts: HashMap::new(), start_gated_task_ids: Default::default(), merge_pipeline_states: Default::default(),
        };
        data.in_progress_tasks.push(facts.task.clone());
        let mut epic = facts.task.clone();
        epic.id = "cas-epic".into();
        epic.status = cas_types::TaskStatus::InProgress;
        epic.task_type = cas_types::TaskType::Epic;
        epic.branch = Some("epic/x".into());
        data.epic_tasks.push(epic);
        supervisor_actionable_state_with_classifiers(&data, Some("cas-epic"), "supervisor", &Default::default(),
            |task, worker| evidence_delivery(&evidence, task, worker),
            |task, _, target, _| evidence_merged_close_blocked(&evidence, task, target),
            |task, worker| evidence_hold(&evidence, task, worker))
    };
    assert!(collect_epic_branch_statuses(&[child.clone()], "epic/x", repo)[0].unmerged_count > 0);
    assert!(matches!(classify(&facts), Some(SupervisorActionableState::MergeBranches { .. })), "genuinely unmerged delivery stays merge-now");

    git(repo, &["cherry-pick", &anchor]);
    // A rewritten delivery has the same app tree on its target, without
    // the reviewed anchor's ancestry. epic_status already reconciles it.
    let row = collect_epic_branch_statuses(&[child], "epic/x", repo).remove(0);
    assert_eq!(row.unmerged_count, 0, "fixture must match epic_status: {row:?}");
    let state = classify(&facts).expect("contained delivery needs a close notice");
    assert!(!matches!(state, SupervisorActionableState::MergeBranches { .. }), "contained delivery cannot demand another merge: {state:?}");
    assert!(state.next_step_text().contains("awaiting worker close"));
    let now = Utc::now();
    let mut tracker = SupervisorStallTracker::default();
    let activity = Some(now - chrono::Duration::seconds(600));
    // A wake needs a full observed actionable interval, so the first sample only starts it.
    assert!(tracker.observe(Some(state.clone()), activity, false, now, 600).wake.is_none());
    assert!(tracker.observe(Some(state.clone()), activity, false, now + chrono::Duration::seconds(600), 600).wake.is_some());
    assert!(tracker.observe(Some(state.clone()), activity, false, now + chrono::Duration::seconds(1200), 600).wake.is_none());
    // Advancing unrelated epic work and supervisor tool activity cannot
    // create another close demand for the same contained delivery.
    std::fs::write(repo.join("other"), "later epic work\n").unwrap();
    git(repo, &["commit", "-am", "later task"]);
    let advanced = classify(&facts).unwrap();
    assert_eq!(state.merged_close_blocked_relay_key(), advanced.merged_close_blocked_relay_key());
    assert!(tracker.observe(Some(advanced), Some(now), false, now + chrono::Duration::seconds(1800), 600).wake.is_none());

    // Legacy tasks can lack an anchor while their actual delivery tip is merged.
    git(repo, &["merge", "-s", "ours", "--no-edit", "factory/wa-cas-a"]);
    facts.anchor = None;
    facts.record.as_mut().unwrap().deliverables.factory_branch_anchor = None;
    let state = classify(&facts).unwrap();
    assert!(!matches!(state, SupervisorActionableState::MergeBranches { .. }), "merged live tip cannot demand another merge: {state:?}");
}
