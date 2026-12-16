use std::collections::HashSet;

use cas_mux::SupervisorCli;
use cas_types::Priority;
use tempfile::TempDir;

use super::super::super::data::TaskSummary;
use super::super::generate_prompt;
use super::super::tests::{default_config, make_data};
use super::*;
use crate::bounded_process::Command;

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

/// `epic/test-epic` seeded with one commit, `factory/<worker>`
/// branched off it. Caller adds worker commits and/or merges on
/// top; returns the tempdir positioned on `factory/<worker>`.
fn init_repo(worker: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "epic/test-epic"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    git(p, &["checkout", "-q", "-b", &format!("factory/{worker}")]);
    dir
}

fn commit_file(dir: &std::path::Path, name: &str) {
    std::fs::write(dir.join(name), "x\n").unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-q", "-m", &format!("feat: {name}")]);
}

fn init_bare_remote() -> TempDir {
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "-q", "--bare"]);
    git(
        remote.path(),
        &["symbolic-ref", "HEAD", "refs/heads/epic/test-epic"],
    );
    remote
}

fn publish_branch(dir: &std::path::Path, remote: &TempDir, branch: &str) {
    let remote_path = remote.path().to_str().unwrap();
    if !dir.join(".git/refs/remotes/origin").exists() {
        git(dir, &["remote", "add", "origin", remote_path]);
    }
    git(dir, &["push", "-q", "-u", "origin", branch]);
}

fn clone_epic(remote: &TempDir) -> TempDir {
    let checkout = tempfile::tempdir().unwrap();
    git(
        checkout.path(),
        &["clone", "-q", remote.path().to_str().unwrap(), "."],
    );
    checkout
}

/// Merge `factory/<worker>` into `epic/test-epic` (fast-forward),
/// leaving the repo checked out on the epic branch.
fn merge_worker_into_epic(dir: &std::path::Path, worker: &str) {
    git(dir, &["checkout", "-q", "epic/test-epic"]);
    git(
        dir,
        &["merge", "-q", "--ff-only", &format!("factory/{worker}")],
    );
}

fn awaiting_merge_data(worker: &str) -> DirectorData {
    let mut data = make_data(0);
    data.agents[0].name = worker.to_string();
    data.in_progress_tasks = vec![TaskSummary {
        id: "cas-6883t".to_string(),
        title: "Freshness test task".to_string(),
        status: TaskStatus::AwaitingMerge,
        priority: Priority::MEDIUM,
        assignee: Some(worker.to_string()),
        task_type: TaskType::Task,
        epic: Some("cas-epic-t".to_string()),
        branch: None,
        updated_at: None,
        epic_verification_owner: None,
    }];
    data.epic_tasks = vec![TaskSummary {
        id: "cas-epic-t".to_string(),
        title: "Test epic".to_string(),
        status: TaskStatus::InProgress,
        priority: Priority::HIGH,
        assignee: None,
        task_type: TaskType::Epic,
        epic: None,
        branch: Some("epic/test-epic".to_string()),
        updated_at: None,
        epic_verification_owner: None,
    }];
    data
}

fn idle_event(worker: &str, task_status: TaskStatus) -> DirectorEvent {
    DirectorEvent::WorkerIdle {
        worker: worker.to_string(),
        active_task: Some(ActiveLeaseSummary {
            task_id: "cas-6883t".to_string(),
            task_title: "Freshness test task".to_string(),
            task_status,
            close_rejected_reason: Some("MERGE REQUIRED".to_string()),
        }),
    }
}

/// cas-26da / GH #322: the relay must use the task-owned delivery
/// target, not the session's unrelated focused epic. `TaskSummary`
/// projects WorkTarget into `branch`, the same target branch close_ops
/// resolves before its merge gate runs.
// app-test #[test]
pub fn merge_required_relay_prefers_declared_work_target_over_parent_epic() {
    let mut data = awaiting_merge_data("recipe-be");
    data.in_progress_tasks[0].branch = Some("main".to_string());
    data.epic_tasks[0].branch = Some("epic/pinned-focus".to_string());
    let event = idle_event("recipe-be", TaskStatus::AwaitingMerge);

    let (parent_epic, target, declared_target) =
        resolve_merge_target_for_task(&data, "cas-6883t");
    assert_eq!(parent_epic.as_deref(), Some("cas-epic-t"));
    assert_eq!(target.as_deref(), Some("main"));
    assert!(declared_target);

    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &default_config(),
        SupervisorCli::Claude,
        SupervisorCli::Claude,
        &HashSet::new(),
        None,
    )
    .expect("AwaitingMerge task must render a relay");

    // cas-6db4: main is the protected default branch, so the relay
    // names the pull-request path, not a local merge and push. The
    // PR's base must still come from the WorkTarget (cas-b62d).

    assert!(
        !prompt.text.contains("epic/pinned-focus"),
        "an unrelated focused epic must never appear as the merge destination: {}",
        prompt.text
    );
}

// app-test #[test]
pub fn ac1_drops_when_branch_already_fully_merged() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");
    merge_worker_into_epic(repo.path(), "recipe-be");

    let data = awaiting_merge_data("recipe-be");
    let event = idle_event("recipe-be", TaskStatus::AwaitingMerge);

    let outcome = check_merge_alert_freshness(&event, &data, repo.path());
    assert!(
        matches!(outcome, MergeAlertFreshness::Stale),
        "already-merged branch must yield Stale (drop the alert): {outcome:?}"
    );
}

// app-test #[test]
pub fn ac1_fetches_and_drops_after_merge_pushed_with_stale_local_epic_ref() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");
    let remote = init_bare_remote();
    publish_branch(repo.path(), &remote, "epic/test-epic");
    publish_branch(repo.path(), &remote, "factory/recipe-be");
    let local_epic_before =
        short_commit_id(&resolve_ref_commit_sha(repo.path(), "epic/test-epic").unwrap());

    let integrator = clone_epic(&remote);
    git(
        integrator.path(),
        &["merge", "-q", "--ff-only", "origin/factory/recipe-be"],
    );
    git(
        integrator.path(),
        &["push", "-q", "origin", "epic/test-epic"],
    );
    assert_eq!(
        short_commit_id(&resolve_ref_commit_sha(repo.path(), "epic/test-epic").unwrap(),),
        local_epic_before,
        "precondition: local epic ref remains stale"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(
                repo.path(),
                "factory/recipe-be",
                "origin/epic/test-epic",
            ),
            KnownUnmergedCount::KnownPositive(1)
        ),
        "precondition: remote-tracking ref has not observed the pushed merge"
    );

    let outcome = check_merge_alert_freshness(
        &idle_event("recipe-be", TaskStatus::AwaitingMerge),
        &awaiting_merge_data("recipe-be"),
        repo.path(),
    );
    assert!(
        matches!(outcome, MergeAlertFreshness::Stale),
        "pushed merge visible on origin must suppress stale-local alert: {outcome:?}"
    );
    assert!(
        matches!(
            known_unmerged_factory_commits(
                repo.path(),
                "factory/recipe-be",
                "origin/epic/test-epic",
            ),
            KnownUnmergedCount::KnownZero
        ),
        "production freshness check must fetch the pushed merge itself"
    );
}

// app-test #[test]
pub fn ac1_drops_when_task_no_longer_awaiting_merge() {
    // Branch genuinely has unmerged commits, but the task's live
    // status has already moved off AwaitingMerge — must not be
    // treated as an actionable merge-required signal.
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");

    let data = awaiting_merge_data("recipe-be");
    let event = idle_event("recipe-be", TaskStatus::InProgress);

    let outcome = check_merge_alert_freshness(&event, &data, repo.path());
    assert!(
        matches!(outcome, MergeAlertFreshness::NotApplicable),
        "task no longer AwaitingMerge must not produce a merge alert: {outcome:?}"
    );
}

/// cas-6eab / GH #74, the load-bearing regression: a MERGE REQUIRED
/// alert generated while the merge was genuinely outstanding must be
/// dropped at the last mile if the merge lands before injection.
///
/// Order matters here and mirrors production: the daemon tick
/// generates prompts FIRST, then runs `handle_epic_change` (which
/// performs merges), then injects. Before this fix `retract_task` was
/// the only state-bearing tag with no last-mile check, so this alert
/// was delivered quoting a tip the epic had already moved past.
// app-test #[test]
pub fn merge_alert_generated_before_the_merge_is_dropped_at_injection() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");

    let data = awaiting_merge_data("recipe-be");
    let event = idle_event("recipe-be", TaskStatus::AwaitingMerge);
    let evidence = match check_merge_alert_freshness(&event, &data, repo.path()) {
        MergeAlertFreshness::Fresh(evidence) => evidence,
        other => panic!("precondition: alert must be live when generated: {other:?}"),
    };
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &default_config(),
        SupervisorCli::Claude,
        SupervisorCli::Claude,
        &HashSet::new(),
        Some(&evidence),
    )
    .expect("live merge alert must render");
    assert_eq!(
        prompt.retract_task.as_deref(),
        Some("cas-6883t"),
        "the alert must carry its task identity for the last-mile check"
    );
    assert!(
        prompt_is_still_deliverable(&prompt, &data, repo.path()),
        "precondition: still deliverable while the merge is outstanding"
    );

    // The merge lands between generation and injection.
    merge_worker_into_epic(repo.path(), "recipe-be");

    assert!(
        !prompt_is_still_deliverable(&prompt, &data, repo.path()),
        "an alert whose merge landed mid-tick must not be injected"
    );
}

/// The same last-mile check must not eat a legitimate alert: a task
/// that is still parked with unmerged commits survives, and so does
/// an unverifiable one (no assignee → nothing to diff).
// app-test #[test]
pub fn last_mile_check_preserves_live_and_unverifiable_merge_alerts() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");
    let data = awaiting_merge_data("recipe-be");
    let prompt = Prompt {
        merge_ready: false, merge_alert: None,
        target: "supervisor".to_string(),
        text: "⚠️ MERGE REQUIRED".to_string(),
        retract_worker: None,
        retract_task: Some("cas-6883t".to_string()),
        retract_epic: None,
        drop_if_worker_assigned: None,
        stall_nudge_task: None,
        durable_retry: false,
    };
    assert!(
        prompt_is_still_deliverable(&prompt, &data, repo.path()),
        "a genuinely outstanding merge must still reach the supervisor"
    );

    let mut unverifiable = data.clone();
    unverifiable.in_progress_tasks[0].assignee = None;
    assert!(
        prompt_is_still_deliverable(&prompt, &unverifiable, repo.path()),
        "no assignee means nothing to diff — uncertainty must deliver, not suppress"
    );
}

/// GH #74's third occurrence, at the same last mile: the task left
/// `AwaitingMerge` (closed by the merge verdict) while the
/// alert was queued behind other prompts in the injection loop.
// app-test #[test]
pub fn merge_alert_is_dropped_when_the_task_reopens_for_changes() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");
    let mut data = awaiting_merge_data("recipe-be");
    let prompt = Prompt {
        merge_ready: false, merge_alert: None,
        target: "supervisor".to_string(),
        text: "⚠️ MERGE REQUIRED".to_string(),
        retract_worker: None,
        retract_task: Some("cas-6883t".to_string()),
        retract_epic: None,
        drop_if_worker_assigned: None,
        stall_nudge_task: None,
        durable_retry: false,
    };

    data.in_progress_tasks[0].status = TaskStatus::Open;
    assert!(
        !prompt_is_still_deliverable(&prompt, &data, repo.path()),
        "a task reopened for changes has no outstanding merge to demand"
    );

    data.in_progress_tasks.clear();
    assert!(
        !prompt_is_still_deliverable(&prompt, &data, repo.path()),
        "a task gone from the snapshot entirely is likewise resolved"
    );
}

// app-test #[test]
pub fn ac2_fresh_evidence_carries_unmerged_count_and_epic_sha() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");
    commit_file(repo.path(), "b.rs");

    let data = awaiting_merge_data("recipe-be");
    let event = idle_event("recipe-be", TaskStatus::AwaitingMerge);

    let outcome = check_merge_alert_freshness(&event, &data, repo.path());
    let evidence = match outcome {
        MergeAlertFreshness::Fresh(e) => e,
        other => {
            panic!("expected Fresh evidence for a genuinely unmerged branch: {other:?}")
        }
    };
    assert_eq!(evidence.task_id, "cas-6883t");
    assert_eq!(evidence.factory_branch, "factory/recipe-be");
    assert_eq!(evidence.unmerged_count, 2);
    assert!(!evidence.epic_sha.is_empty(), "epic SHA must be captured");

    // The alert text itself must embed the evidence inline (AC2).
    let config = default_config();
    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &config,
        SupervisorCli::Claude,
        SupervisorCli::Claude,
        &HashSet::new(),
        Some(&evidence),
    )
    .expect("AwaitingMerge idle with fresh evidence must produce a prompt");

    assert!(
        prompt.text.contains(&evidence.epic_sha),
        "alert text must include the epic SHA the check ran against: {}",
        prompt.text
    );
}

// app-test #[test]
pub fn ac2_genuine_unmerged_alert_discloses_local_origin_ref_split() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");
    commit_file(repo.path(), "b.rs");
    let remote = init_bare_remote();
    publish_branch(repo.path(), &remote, "epic/test-epic");
    publish_branch(repo.path(), &remote, "factory/recipe-be");

    let integrator = clone_epic(&remote);
    commit_file(integrator.path(), "unrelated.rs");
    git(
        integrator.path(),
        &["push", "-q", "origin", "epic/test-epic"],
    );
    let data = awaiting_merge_data("recipe-be");
    let event = idle_event("recipe-be", TaskStatus::AwaitingMerge);
    let evidence = match check_merge_alert_freshness(&event, &data, repo.path()) {
        MergeAlertFreshness::Fresh(evidence) => evidence,
        other => panic!("genuinely unmerged branch must still alert: {other:?}"),
    };
    assert_eq!(evidence.unmerged_count, 2);
    assert_eq!(evidence.checked_epic_ref, "origin/epic/test-epic");
    assert!(evidence.ref_disagreement.is_some());

    let prompt = generate_prompt(
        &event,
        &data,
        &data,
        "supervisor",
        &default_config(),
        SupervisorCli::Claude,
        SupervisorCli::Claude,
        &HashSet::new(),
        Some(&evidence),
    )
    .unwrap();

    assert!(prompt.text.contains("origin/epic/test-epic"));
}

// app-test #[test]
pub fn origin_positive_overrides_local_zero_and_keeps_alert_actionable() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");
    let remote = init_bare_remote();
    publish_branch(repo.path(), &remote, "epic/test-epic");
    publish_branch(repo.path(), &remote, "factory/recipe-be");

    // Merge only in this checkout. The local epic contains the work,
    // but the authoritative remote epic still does not.
    merge_worker_into_epic(repo.path(), "recipe-be");
    assert!(matches!(
        known_unmerged_factory_commits(repo.path(), "factory/recipe-be", "epic/test-epic",),
        KnownUnmergedCount::KnownZero
    ));
    assert!(matches!(
        known_unmerged_factory_commits(
            repo.path(),
            "factory/recipe-be",
            "origin/epic/test-epic",
        ),
        KnownUnmergedCount::KnownPositive(1)
    ));

    let evidence = match check_merge_alert_freshness(
        &idle_event("recipe-be", TaskStatus::AwaitingMerge),
        &awaiting_merge_data("recipe-be"),
        repo.path(),
    ) {
        MergeAlertFreshness::Fresh(evidence) => evidence,
        other => panic!(
            "origin-positive state needs an actionable push/merge alert, got {other:?}"
        ),
    };
    assert_eq!(evidence.checked_epic_ref, "origin/epic/test-epic");
    assert_eq!(evidence.unmerged_count, 1);
    assert!(evidence.push_required);
    assert!(
        evidence.ref_disagreement.is_some(),
        "local-zero/origin-positive divergence must be disclosed"
    );

    let prompt = generate_prompt(
        &idle_event("recipe-be", TaskStatus::AwaitingMerge),
        &awaiting_merge_data("recipe-be"),
        &awaiting_merge_data("recipe-be"),
        "supervisor",
        &default_config(),
        SupervisorCli::Claude,
        SupervisorCli::Claude,
        &HashSet::new(),
        Some(&evidence),
    )
    .unwrap();
}

fn observation(
    epic_ref: &str,
    commit_id: Option<&str>,
    count: KnownUnmergedCount,
) -> MergeRefObservation {
    MergeRefObservation {
        epic_ref: epic_ref.to_string(),
        commit_id: commit_id.map(str::to_string),
        count,
    }
}

// app-test #[test]
pub fn unknown_observation_matrix_is_conservative() {
    let unknown_local = observation("epic/test-epic", None, KnownUnmergedCount::Unknown);
    let unknown_origin =
        observation("origin/epic/test-epic", None, KnownUnmergedCount::Unknown);
    assert!(matches!(
        classify_merge_alert_observations(
            "cas-6883t",
            "factory/recipe-be",
            unknown_local.clone(),
            unknown_origin.clone(),
        ),
        MergeAlertFreshness::NotApplicable
    ));

    let positive_local = observation(
        "epic/test-epic",
        Some("1111111111111111111111111111111111111111"),
        KnownUnmergedCount::KnownPositive(2),
    );
    let positive_origin = observation(
        "origin/epic/test-epic",
        Some("2222222222222222222222222222222222222222"),
        KnownUnmergedCount::KnownPositive(3),
    );

    match classify_merge_alert_observations(
        "cas-6883t",
        "factory/recipe-be",
        unknown_local,
        positive_origin,
    ) {
        MergeAlertFreshness::Fresh(evidence) => {
            assert_eq!(evidence.unmerged_count, 3);
            assert_eq!(evidence.checked_epic_ref, "origin/epic/test-epic");
        }
        other => panic!("Unknown/Positive must remain actionable: {other:?}"),
    }

    match classify_merge_alert_observations(
        "cas-6883t",
        "factory/recipe-be",
        positive_local,
        unknown_origin,
    ) {
        MergeAlertFreshness::Fresh(evidence) => {
            assert_eq!(evidence.unmerged_count, 2);
            assert_eq!(evidence.checked_epic_ref, "epic/test-epic");
        }
        other => panic!("Positive/Unknown must remain actionable: {other:?}"),
    }
}

// app-test #[test]
pub fn not_applicable_when_epic_branch_unresolvable() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");

    let mut data = awaiting_merge_data("recipe-be");
    data.epic_tasks.clear(); // epic link present on the task, but epic row missing
    let event = idle_event("recipe-be", TaskStatus::AwaitingMerge);

    let outcome = check_merge_alert_freshness(&event, &data, repo.path());
    assert!(
        matches!(outcome, MergeAlertFreshness::NotApplicable),
        "unresolvable epic branch must not silently drop a possibly-valid alert: {outcome:?}"
    );
}

// app-test #[test]
pub fn ac3_dedup_suppresses_identical_repeat_but_allows_changed_evidence() {
    let mut detector = crate::factory::director::events::DirectorEventDetector::new(
        vec!["recipe-be".to_string()],
        "supervisor".to_string(),
    );

    assert!(
        detector.merge_alert_should_emit("cas-6883t", "tip-a", "success"),
        "first emission with this evidence must be allowed"
    );
    assert!(
        !detector.merge_alert_should_emit("cas-6883t", "tip-a", "success"),
        "identical repeat evidence must be suppressed (AC3)"
    );
    assert!(
        detector.merge_alert_should_emit("cas-6883t", "tip-b", "success"),
        "changed delivery tip must re-emit"
    );
    assert!(
        detector.merge_alert_should_emit("cas-6883t", "tip-b", "failure"),
        "changed CI conclusion must re-emit"
    );
    assert!(
        !detector.merge_alert_should_emit("cas-6883t", "tip-b", "failure"),
        "repeat of the new evidence must again be suppressed"
    );
}

// --- cas-e48f: check_merge_alert_freshness_for_task — the sweep-time
// counterpart keyed on task_id, re-checked against the live epic tip
// at sweep time rather than an event snapshot from generation time.

/// AC1: the alert's merge has since landed — retract.
// app-test #[test]
pub fn task_sweep_stale_when_branch_already_fully_merged() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");
    merge_worker_into_epic(repo.path(), "recipe-be");

    let data = awaiting_merge_data("recipe-be");
    let outcome = check_merge_alert_freshness_for_task("cas-6883t", &data, repo.path());
    assert!(
        matches!(outcome, MergeAlertFreshness::Stale),
        "landed merge must be Stale (retract the queued row): {outcome:?}"
    );
}

// app-test #[test]
pub fn task_sweep_fetches_and_retracts_after_pushed_merge_with_stale_local_epic_ref() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");
    let remote = init_bare_remote();
    publish_branch(repo.path(), &remote, "epic/test-epic");
    publish_branch(repo.path(), &remote, "factory/recipe-be");
    let local_epic_before =
        short_commit_id(&resolve_ref_commit_sha(repo.path(), "epic/test-epic").unwrap());

    let integrator = clone_epic(&remote);
    git(
        integrator.path(),
        &["merge", "-q", "--ff-only", "origin/factory/recipe-be"],
    );
    git(
        integrator.path(),
        &["push", "-q", "origin", "epic/test-epic"],
    );
    assert_eq!(
        short_commit_id(&resolve_ref_commit_sha(repo.path(), "epic/test-epic").unwrap(),),
        local_epic_before,
        "precondition: queued-row sweep begins with stale local epic"
    );

    let outcome = check_merge_alert_freshness_for_task(
        "cas-6883t",
        &awaiting_merge_data("recipe-be"),
        repo.path(),
    );
    assert!(
        matches!(outcome, MergeAlertFreshness::Stale),
        "supervisor alert must retract using origin evidence: {outcome:?}"
    );
}

/// AC1 (task no longer tracked): if the task has fallen out of the
/// current in_progress snapshot entirely (closed, reset elsewhere),
/// the alert's premise no longer holds — retract.
// app-test #[test]
pub fn task_sweep_stale_when_task_no_longer_in_progress() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");

    let mut data = awaiting_merge_data("recipe-be");
    data.in_progress_tasks.clear();

    let outcome = check_merge_alert_freshness_for_task("cas-6883t", &data, repo.path());
    assert!(
        matches!(outcome, MergeAlertFreshness::Stale),
        "task absent from the current snapshot must be Stale: {outcome:?}"
    );
}

/// Reopened for changes since the alert was written — retract.
// app-test #[test]
pub fn task_sweep_stale_when_task_reopened_for_changes() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");

    let mut data = awaiting_merge_data("recipe-be");
    data.in_progress_tasks[0].status = TaskStatus::Open;

    let outcome = check_merge_alert_freshness_for_task("cas-6883t", &data, repo.path());
    assert!(
        matches!(outcome, MergeAlertFreshness::Stale),
        "task reopened for changes must be Stale: {outcome:?}"
    );
}

/// AC2: merge is still genuinely outstanding — preserve (Fresh).
// app-test #[test]
pub fn task_sweep_preserves_when_still_genuinely_outstanding() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");
    commit_file(repo.path(), "b.rs");

    let data = awaiting_merge_data("recipe-be");
    let outcome = check_merge_alert_freshness_for_task("cas-6883t", &data, repo.path());
    match outcome {
        MergeAlertFreshness::Fresh(evidence) => {
            assert_eq!(evidence.unmerged_count, 2);
            assert_eq!(evidence.task_id, "cas-6883t");
        }
        other => panic!("still-outstanding merge must be Fresh: {other:?}"),
    }
}

/// AC4: the epic tip moved for an UNRELATED reason (a second,
/// unrelated worker's branch merged into the epic) but THIS task's
/// own commits are still unmerged — must NOT be retracted. Proves
/// the sweep re-diffs against the live tip rather than trusting any
/// snapshot captured when the row was written.
// app-test #[test]
pub fn task_sweep_preserves_when_epic_tip_moved_for_unrelated_reason() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");

    // A second, unrelated worker merges into the epic branch first —
    // the epic tip moves, but recipe-be's own commit is still
    // unmerged.
    git(repo.path(), &["checkout", "-q", "epic/test-epic"]);
    git(
        repo.path(),
        &["checkout", "-q", "-b", "factory/other-worker"],
    );
    commit_file(repo.path(), "unrelated.rs");
    merge_worker_into_epic(repo.path(), "other-worker");

    let data = awaiting_merge_data("recipe-be");
    let outcome = check_merge_alert_freshness_for_task("cas-6883t", &data, repo.path());
    match outcome {
        MergeAlertFreshness::Fresh(evidence) => {
            assert_eq!(
                evidence.unmerged_count, 1,
                "recipe-be's own unmerged commit must still be counted \
                         even though the epic tip moved for an unrelated reason"
            );
        }
        other => panic!(
            "an unrelated epic-tip move must not retract a still-outstanding \
                     alert: {other:?}"
        ),
    }
}

/// `NotApplicable` when the epic branch can't be resolved from this
/// snapshot — mirrors `check_merge_alert_freshness`'s stance: don't
/// silently drop a possibly-valid alert over a data-linking gap.
// app-test #[test]
pub fn task_sweep_not_applicable_when_epic_branch_unresolvable() {
    let repo = init_repo("recipe-be");
    commit_file(repo.path(), "a.rs");

    let mut data = awaiting_merge_data("recipe-be");
    data.epic_tasks.clear();

    let outcome = check_merge_alert_freshness_for_task("cas-6883t", &data, repo.path());
    assert!(
        matches!(outcome, MergeAlertFreshness::NotApplicable),
        "unresolvable epic branch must not silently retract: {outcome:?}"
    );
}
