// Drives `cas_factory_runtime::factory::daemon::runtime::ci_watch` through hosts only this application installs.

use crate::ui::factory::daemon::runtime::ci_watch::recent_runs_key;
use crate::ui::factory::daemon::runtime::ci_watch::tests::*;
use crate::ui::factory::daemon::runtime::ci_watch::*;
use cas_store::{PromptQueueStore, SqlitePromptQueueStore};
use crate::gh_budget::{ci_cache_key, ci_host};
use crate::test_env_guard::TestEnvGuard;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::time::Duration;

#[test]
fn same_sha_rerun_arms_a_new_completion_once_cas_f16b() {
    use crate::ui::factory::daemon::runtime::queue_and_events::{self, ReminderTriggerContext};
    let env = TestEnvGuard::temp_home();
    let project = env.home().join("project");
    std::fs::create_dir_all(project.join(".github/workflows")).unwrap();
    std::fs::write(project.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
    let root = crate::store::init_cas_dir(&project).unwrap();
    let mut owner = cas_types::Agent::new_with_role("rerun-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    owner.factory_session = Some("rerun-session".into());
    crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
    let mut task = cas_types::Task::new("cas-f16b-rerun".into(), "CI retry".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.assignee = Some(owner.id.clone());
    task.deliverables.factory_branch_anchor = Some(FIXTURE_SHA.into());
    task.deliverables.work_target = Some(cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() });
    crate::store::open_task_store_local(&root).unwrap().add(&task).unwrap();
    let reminders = crate::store::open_reminder_store(&root).unwrap();
    // A manual subscription can deliver attempt 1 before the automatic one.
    reminders.create_with_scope(&owner.id, None, "manual", cas_store::ReminderTriggerType::Event,
        None, Some("ci_completed"), Some(&serde_json::json!({"sha": FIXTURE_SHA, "workflow": "CI"})),
        0, Some("rerun-session"), None, true, Some(&task.id)).unwrap();
    crate::factory_delivery_wake::arm_task(&root, &task, &owner.id).unwrap();
    let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
    let records = crate::store::open_supervisor_queue_store(&root).unwrap();
    let names = std::collections::HashMap::from([(owner.id.clone(), owner.name.clone())]);
    let fire = |transport: &FakeTransport| {
        let candidates = queue_and_events::reminders::ci_completed_candidates(&root, "rerun-session");
        let wakes = collect_ci_wakes(transport, &candidates);
        assert_eq!(wakes.len(), if transport.runs[0].run_attempt <= 1 { 2 } else { 1 });
        for wake in &wakes {
            queue_and_events::fire_reminder(&wake.reminder, &reminders, &Some(records.clone()), &Some(prompts.clone()),
                "rerun-session", "supervisor", &names, Some(&ReminderTriggerContext::ci(wake)), &root);
        }
    };
    let mut transport = recorded_runs("completed", Some("success"));
    // The fixture also has a default-branch push at the same SHA.
    transport.runs.retain(|run| run.id == 38603274883);
    assert_eq!(transport.runs.len(), 1);
    transport.runs[0].run_attempt = 0;
    fire(&transport);
    assert_eq!(prompts.peek_all(20).unwrap().len(), 1);
    assert!(reminders.list_for_task(&task.id).unwrap().iter().any(|row|
        row.status == cas_store::ReminderStatus::Cancelled && row.fired_event.is_some()));
    crate::factory_delivery_wake::arm_task(&root, &task, &owner.id).unwrap();
    assert!(queue_and_events::reminders::ci_completed_candidates(&root, "rerun-session").is_empty());
    reminders.create_with_scope(&owner.id, None, "unrelated workflow", cas_store::ReminderTriggerType::Event,
        None, Some("ci_completed"), Some(&serde_json::json!({"sha": FIXTURE_SHA, "workflow": "Release"})),
        0, Some("rerun-session"), None, true, Some(&task.id)).unwrap();
    for (attempt, status) in [(2, "in_progress"), (3, "completed")] {
        assert!(delivery_ci_rearms(&root, "rerun-session", &transport).unwrap().is_empty());
        transport.runs[0].run_attempt = attempt;
        transport.runs[0].status = status.into();
        let rearms = delivery_ci_rearms(&root, "rerun-session", &transport).unwrap();
        assert_eq!(rearms.len(), 1);
        if attempt == 2 {
            crate::factory_ci_retry::arm(&root, &crate::factory_ci_retry::Retry {
                task: task.id.clone(), worktree: "worker".into(), branch: "factory/worker".into(),
                sha: FIXTURE_SHA.into(), ci_sha: FIXTURE_SHA.into(), target: "main".into(),
                repo: project.clone(), supervisor: owner.id.clone(), session: "rerun-session".into(),
                force: false, allow_trunk: false, cleanup: None, armed_at: Some(chrono::Utc::now()), delivery: None, ci_rerun: Vec::new(), fast_lane: false, gate_hold: None, unparked: None,
            }).unwrap();
        }
        for _ in 0..2 {
            let (supervisor, id, filter) = &rearms[0];
            crate::factory_delivery_wake::arm_event(&root, supervisor, id, "ci_completed", filter, true).unwrap();
        }
        assert!(delivery_ci_rearms(&root, "rerun-session", &transport).unwrap().is_empty());
        if status == "in_progress" {
            let candidates = queue_and_events::reminders::ci_completed_candidates(&root, "rerun-session");
            assert!(collect_ci_wakes(&transport, &candidates).is_empty());
        }
        transport.runs[0].status = "completed".into();
        fire(&transport);
    }
    let history = reminders.list_for_task(&task.id).unwrap();
    let fired: Vec<_> = history.iter().filter(|row| row.status == cas_store::ReminderStatus::Fired).collect();
    assert_eq!(fired.len(), 3);
    assert_eq!(fired.iter().map(|row| row.fired_event.as_ref().unwrap()["data"]["runs"][0]["attempt"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(prompts.peek_all(20).unwrap().len(), 3);

    task.deliverables.green_merge_commit = Some("f".repeat(40));
    crate::store::open_task_store_local(&root).unwrap().update(&task).unwrap();
    transport.runs[0].run_attempt = 4;
    assert!(delivery_ci_rearms(&root, "rerun-session", &transport).unwrap().is_empty());
}

#[test]
fn replaced_delivery_ci_watch_ends_but_explicit_reminder_stays_cas_33fb() {
    use crate::ui::factory::daemon::runtime::queue_and_events;
    let env = TestEnvGuard::temp_home();
    let project = env.home().join("project");
    std::fs::create_dir_all(project.join(".github/workflows")).unwrap();
    std::fs::write(project.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
    let root = crate::store::init_cas_dir(&project).unwrap();
    let mut owner = cas_types::Agent::new_with_role("replaced-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    owner.factory_session = Some("replaced-session".into());
    crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
    let mut task = cas_types::Task::new("cas-33fb-replaced".into(), "Replaced delivery".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.assignee = Some(owner.id.clone());
    task.deliverables.factory_branch_anchor = Some(FIXTURE_SHA.into());
    task.deliverables.work_target = Some(cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() });
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    tasks.add(&task).unwrap();
    crate::factory_delivery_wake::arm_task(&root, &task, &owner.id).unwrap();
    let reminders = crate::store::open_reminder_store(&root).unwrap();
    reminders.create_with_scope(&owner.id, None, "manual", cas_store::ReminderTriggerType::Event,
        None, Some("ci_completed"), Some(&serde_json::json!({"sha": FIXTURE_SHA, "workflow": "CI"})),
        0, Some("replaced-session"), None, true, Some(&task.id)).unwrap();
    let candidates = || queue_and_events::reminders::ci_completed_candidates(&root, "replaced-session");
    assert_eq!(candidates().len(), 2);

    let replacement = "b".repeat(40);
    task.deliverables.historical_factory_branch_anchors = vec![FIXTURE_SHA.into()];
    task.deliverables.factory_branch_anchor = Some(replacement.clone());
    tasks.update(&task).unwrap();
    crate::factory_delivery_wake::arm_task(&root, &task, &owner.id).unwrap();

    let mut live: Vec<_> = candidates().into_iter()
        .map(|(row, condition)| (condition.sha, row.trigger_filter.unwrap()["delivery_wake"] == true))
        .collect();
    live.sort();
    assert_eq!(live, [(replacement, true), (FIXTURE_SHA.to_string(), false)]);
    task.deliverables.green_merge_commit = Some("f".repeat(40));
    tasks.update(&task).unwrap();
    let live = candidates();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].1.sha, FIXTURE_SHA, "publication leaves manual watches intact");
    assert!(reminders.list_for_task(&task.id).unwrap().iter().any(|row| row.status == cas_store::ReminderStatus::Cancelled
        && row.trigger_filter.as_ref().is_some_and(|filter| filter["delivery_wake"] == true && filter["sha"] == FIXTURE_SHA)));
}

/// cas-be96: domdms has no workflow named CI and its parked deliveries
/// were already on staging; each armed a CI watch that polled GitHub every
/// 30 s forever, re-armed by the watchdog after a manual cancel.
#[test]
fn delivery_wake_arms_no_ci_watch_that_cannot_fire_cas_be96() {
    use crate::ui::factory::daemon::runtime::queue_and_events;
    let env = TestEnvGuard::temp_home();
    let project = env.home().join("downstream");
    std::fs::create_dir_all(&project).unwrap();
    git(&project, &["init", "-q", "-b", "staging"]);
    git(&project, &["config", "user.email", "test@example.com"]);
    git(&project, &["config", "user.name", "Test"]);
    git(&project, &["commit", "--allow-empty", "-qm", "merged delivery"]);
    let merged = git_output(&project, &["rev-parse", "HEAD"]);
    git(&project, &["checkout", "-qb", "factory/worker"]);
    git(&project, &["commit", "--allow-empty", "-qm", "parked delivery"]);
    let parked = git_output(&project, &["rev-parse", "HEAD"]);
    let root = crate::store::init_cas_dir(&project).unwrap();
    let mut owner = cas_types::Agent::new_with_role("be96-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    owner.factory_session = Some("be96".into());
    crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let reminders = crate::store::open_reminder_store(&root).unwrap();
    let arm = |id: &str, sha: &str| {
        let mut task = cas_types::Task::new(id.into(), "Downstream delivery".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.assignee = Some(owner.id.clone());
        task.deliverables.factory_branch_anchor = Some(sha.into());
        task.deliverables.work_target = Some(cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "staging".into() });
        if tasks.get(id).is_err() { tasks.add(&task).unwrap(); }
        crate::factory_delivery_wake::arm_task(&root, &task, &owner.id).unwrap();
        let rows = reminders.list_for_task(id).unwrap();
        assert!(rows.iter().any(|row| row.trigger_event.as_deref() == Some("branch_contained_in")), "{id}");
        rows.iter().filter(|row| row.trigger_event.as_deref() == Some("ci_completed")).count()
    };
    // No workflow named CI: the delivery keeps only its landing watch.
    assert_eq!(arm("cas-be96-parked", &parked), 0);
    std::fs::create_dir_all(project.join(".github/workflows")).unwrap();
    std::fs::write(project.join(".github/workflows/pr.yml"), "name: Pull request CI\non: pull_request\n").unwrap();
    assert_eq!(arm("cas-be96-parked", &parked), 0, "a name containing CI is not CI");
    // The incident's pre-existing watch, and two daemon ticks over it:
    // GitHub sees no per-commit run read for either delivery.
    assert_eq!(arm("cas-be96-legacy", &merged), 0);
    crate::factory_delivery_wake::arm_event(&root, &owner, "cas-be96-legacy", "ci_completed",
        &serde_json::json!({"sha": merged, "workflow": "CI"}), false).unwrap();
    struct Counting(std::cell::Cell<u32>);
    impl CiTransport for Counting {
        fn completed_runs(&self) -> Result<Vec<CiRun>, CiWatchError> { Ok(Vec::new()) }
        fn failing_job(&self, _: u64) -> Result<Option<String>, CiWatchError> { Ok(None) }
        fn failed_log(&self, _: u64) -> Result<Option<String>, CiWatchError> { Ok(None) }
        fn merge_queue_pull_requests(&self) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> { Ok(Vec::new()) }
        fn delivery_pull_requests(&self, _: &str) -> Result<Vec<DeliveryPullRequest>, CiWatchError> { Ok(Vec::new()) }
        fn runs_for_sha(&self, _: &str) -> Result<Vec<CiRun>, CiWatchError> {
            self.0.set(self.0.get() + 1);
            Ok(Vec::new())
        }
    }
    let github = Counting(std::cell::Cell::new(0));
    for _ in 0..2 {
        delivery_ci_rearms(&root, "be96", &github).unwrap();
        collect_ci_wakes(&github, &queue_and_events::reminders::ci_completed_candidates(&root, "be96"));
    }
    assert_eq!(github.0.get(), 0);
    std::fs::write(project.join(".github/workflows/ci.yml"), "name: CI # lane\non: push\n").unwrap();
    assert_eq!(arm("cas-be96-merged", &merged), 0, "already on the target");
    assert_eq!(arm("cas-be96-parked", &parked), 1);
    // A watch already armed for a workflow the repo lacks is never probed.
    crate::factory_delivery_wake::arm_event(&root, &owner, "cas-be96-parked", "ci_completed",
        &serde_json::json!({"sha": parked, "workflow": "main-build"}), false).unwrap();
    let probed: Vec<_> = queue_and_events::reminders::ci_completed_candidates(&root, "be96").into_iter()
        .map(|(_, condition)| condition.workflow).collect();
    assert_eq!(probed, [Some("CI".to_string()), Some("CI".to_string())], "main-build is never probed");
}

/// cas-0bc1 (soundwave and prowl, Nov 22): each pending `ci_completed`
/// reminder and each parked delivery cost one run read per commit per 30 s
/// poll, and exhausted the shared quota (4,319 core calls an hour). Forty
/// commits over ten polls cost one run list a poll. When the page no
/// longer covers them, the same watches share the background allowance.
#[test]
fn parked_commits_cost_one_run_list_a_poll_not_one_read_each_cas_0bc1() {
    use crate::ui::factory::daemon::runtime::queue_and_events;
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    env.set("GH_HOST", "github.com");
    let project = env.home().join("project");
    std::fs::create_dir_all(project.join(".github/workflows")).unwrap();
    std::fs::write(project.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
    let root = crate::store::init_cas_dir(&project).unwrap();
    let mut owner = cas_types::Agent::new_with_role("bc1-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    owner.factory_session = Some("bc1".into());
    crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
    const PARKED: usize = 40;
    const POLLS: usize = 10;
    let shas: Vec<String> = (1..=PARKED).map(|n| format!("{n:040x}")).collect();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    for (n, sha) in shas.iter().enumerate() {
        let mut task = cas_types::Task::new(format!("cas-0bc1-{n}"), "Parked commit".into());
        task.assignee = Some(owner.id.clone());
        tasks.add(&task).unwrap();
        crate::factory_delivery_wake::arm_event(&root, &owner, &task.id, "ci_completed",
            &serde_json::json!({"sha": sha, "workflow": "CI"}), false).unwrap();
    }
    let dir = env.home().join("gh");
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: &str, body: serde_json::Value| std::fs::write(dir.join(name), body.to_string()).unwrap();
    write("runs.json", serde_json::json!({"workflow_runs": []}));
    write("checks.json", serde_json::json!({"check_runs": []}));
    let gh = dir.join("gh");
    crate::test_paths::warm_stub(&gh, &r#"#!/bin/sh
if [ "$1" = repo ]; then echo '{"nameWithOwner":"org/repo"}'; exit 0; fi
echo "$@" >> 'DIR/calls.log'
if [ -f 'DIR/page-tag' ]; then
  case "$4" in
    repos/org/repo/actions/runs)
      case "$6" in head_sha=*) file=by-sha; tag=active ;; *) file=runs; tag=$(cat 'DIR/page-tag') ;; esac
      case "$*" in *"If-None-Match: $tag"*) printf 'HTTP/2.0 304 Not Modified\n\n'; exit 1 ;; esac
      printf 'HTTP/2.0 200 OK\nEtag: %s\n\n' "$tag"; cat "DIR/$file.json"; exit ;;
    repos/org/repo/commits/*/check-runs)
      tip=${4%/check-runs}; cat "DIR/${tip##*/}.json"; exit ;;
  esac
fi
case "$4" in
  repos/org/repo/actions/runs) case "$6" in
    head_sha=FIRST) exit 1 ;;
    head_sha=LAST) printf 'HTTP/2.0 200 OK\nEtag: current\n\n'; cat 'DIR/by-sha.json' ;;
    head_sha=*) case "$*" in
      *"If-None-Match: empty"*) printf 'HTTP/2.0 304 Not Modified\n\n'; exit 1 ;;
      *) printf 'HTTP/2.0 200 OK\nEtag: empty\n\n{"workflow_runs":[]}' ;;
    esac ;;
    *) cat 'DIR/runs.json' ;;
  esac ;;
  repos/org/repo/commits/*/check-runs) cat 'DIR/checks.json' ;;
  repos/org/repo/actions/runs/7/jobs) cat 'DIR/jobs.json' ;;
  repos/org/repo/branches/*) cat 'DIR/branch.json' ;;
  *) exit 97 ;;
esac
"#.replace("DIR", &dir.display().to_string()).replace("FIRST", &shas[0]).replace("LAST", &shas[PARKED - 1]));
    let calls = || std::fs::read_to_string(dir.join("calls.log")).map_or(0, |log| log.lines().count());
    // Polls are 30 s apart, past the shared run list's lifetime (cas-2c0b8).
    let transport = || {
        crate::gh_budget::invalidate(&recent_runs_key("org/repo"));
        GhCiTransport {
            repo: "org/repo".to_string(), cwd: project.clone(), gh_binary: gh.clone(),
            completed: Default::default(), recent: Default::default(),
        }
    };
    // A poll builds its own transport. Nothing has run yet for any commit.
    let poll = |count: usize| {
        for _ in 0..count {
            let candidates = queue_and_events::reminders::ci_completed_candidates(&root, "bc1");
            assert_eq!(candidates.len(), PARKED);
            assert!(collect_ci_wakes(&transport(), &candidates).is_empty());
        }
    };
    poll(POLLS);
    assert!(calls() <= POLLS + 1, "{} core calls for {PARKED} commits over {POLLS} polls", calls());

    // All readers sharing the same page can share its checks.
    let sha = &shas[PARKED - 1];
    let run = |attempt: u64, status: &str| serde_json::json!({"workflow_runs": [{"id": 7, "run_attempt": attempt,
        "name": "CI", "head_branch": "factory/x", "head_sha": sha, "html_url": "https://github.test/runs/7",
        "status": status, "conclusion": (status == "completed").then_some("success"), "event": "push", "check_suite_id": 7}]});
    write("checks.json", serde_json::json!({"check_runs": [{"id": 1, "name": "CI", "status": "completed",
        "conclusion": "success", "check_suite": {"id": 7}}]}));
    write("runs.json", run(1, "completed"));
    let before = calls();
    let shared = transport();
    for _ in 0..5 {
        assert_eq!(shared.runs_for_sha(sha).unwrap().len(), 1);
        assert_eq!(shared.check_runs_for_sha(sha).unwrap().unwrap().len(), 1);
    }
    assert_eq!(calls() - before, 2);

    // A rerun is seen in the run list, and the finished checks are read again.
    write("runs.json", run(2, "in_progress"));
    assert!(transport().runs_for_sha(sha).unwrap().iter().any(|run| run.status != "completed"));
    write("runs.json", run(2, "completed"));
    let before = calls();
    let polled = transport();
    polled.runs_for_sha(sha).unwrap();
    polled.check_runs_for_sha(sha).unwrap();
    assert_eq!(calls() - before, 2);

    // A red run's failing job and its branch tip are read once while it stays red.
    write("jobs.json", serde_json::json!({"jobs": [{"name": "Scoped Validation", "conclusion": "failure", "steps": []}]}));
    write("branch.json", serde_json::json!({"commit": {"sha": "abc"}}));
    let before = calls();
    for _ in 0..5 {
        let polled = transport();
        assert_eq!(polled.failing_job(7).unwrap().as_deref(), Some("Scoped Validation"));
        assert_eq!(polled.branch_tip("factory/x").unwrap().as_deref(), Some("abc"));
    }
    assert_eq!(calls() - before, 2);

    // Two fired deliveries share the rotation with pending rows. The first
    // probe fails permanently. The last also has two new manual subscribers.
    let reminders = crate::store::open_reminder_store(&root).unwrap();
    for index in [0, PARKED - 1] {
        let mut task = tasks.get(&format!("cas-0bc1-{index}")).unwrap();
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(shas[index].clone());
        tasks.update(&task).unwrap();
        let row = reminders.list_for_task(&task.id).unwrap().remove(0);
        reminders.mark_fired(row.id, Some(&serde_json::json!({"event_type": "ci_completed",
            "data": {"sha": shas[index], "runs": [{"id": 7, "attempt": 1}]}}))).unwrap();
    }
    for (target, filter) in [("peer", serde_json::json!({"sha": sha})),
                              ("other", serde_json::json!({"sha": sha, "workflow": "CI"}))] {
        reminders.create_with_scope(&owner.id, Some(target), "new watch", cas_store::ReminderTriggerType::Event,
            None, Some("ci_completed"), Some(&filter), 0, Some("bc1"), None, true, None).unwrap();
    }
    git(&project, &["init", "-q"]);
    git(&project, &["remote", "add", "origin", "https://github.com/org/repo.git"]);
    env.set(crate::github_repo::GH_BIN_ENV, &gh);
    // Simulate a restart with a completed answer on disk and no local
    // observation of this attempt under the new account.
    env.set("GH_TOKEN", "restarted-fixture");
    crate::gh_budget::remember(&crate::gh_budget::check_runs_key("org/repo", sha, &ci_host()),
        &std::fs::read(dir.join("checks.json")).unwrap());
    crate::gh_budget::conditional_read_by(
        &ci_cache_key(&format!("runs-by-sha org/repo {sha}")), |_| Duration::ZERO,
        |_| Ok::<_, CiWatchError>(crate::gh_budget::Conditional::Modified {
            body: run(1, "completed").to_string().into_bytes(), etag: Some("previous".into()),
        }),
    ).unwrap();
    write("by-sha.json", run(2, "completed"));
    write("checks.json", serde_json::json!({"check_runs": [{"id": 2, "name": "CI", "status": "in_progress",
        "conclusion": null, "check_suite": {"id": 7}}]}));
    let others: Vec<_> = (0..100u64).map(|n| serde_json::json!({"id": 1000 + n, "run_attempt": 1,
        "name": "CI", "head_branch": "main", "head_sha": format!("{:040x}", 5000 + n),
        "html_url": "https://github.test/runs/x", "status": "completed", "conclusion": "success",
        "event": "push", "check_suite_id": 1000 + n})).collect();
    write("runs.json", serde_json::json!({"workflow_runs": others}));
    let before = calls();
    let mut reached = 0;
    for tick in 0..2 * POLLS {
        env.set("CAS_TEST_GH_BUDGET_NOW", (1000 + 30 * tick).to_string());
        age_gh_cache(env.home(), 30);
        let start = calls();
        let observed = read_github(&root, &project, "bc1", &BTreeSet::new(), &BTreeSet::new(),
            &BTreeSet::new(), &BTreeSet::new(), &Default::default()).unwrap();
        let log = std::fs::read_to_string(dir.join("calls.log")).unwrap();
        let requests = log.lines().skip(start).collect::<Vec<_>>();
        assert!(requests.len() < 10, "must leave room in the ten-call refill: {requests:?}");
        let (wakes, waiting) = observed.ci_wakes;
        assert!(waiting);
        if !requests.iter().any(|line| line.contains(sha)) {
            assert!(wakes.is_empty() && observed.ci_rearms.is_empty());
            continue;
        }
        reached += 1;
        assert_eq!(requests.iter().filter(|line| line.contains(sha)).count(), 2, "one run and one check");
        if reached == 1 {
            assert!(requests.iter().any(|line| line.contains("If-None-Match: previous")));
            assert!(wakes.is_empty(), "previous attempt's green checks cannot settle the rerun");
            let [(supervisor, task, filter)] = observed.ci_rearms.as_slice() else { panic!("expected one rearm") };
            crate::factory_delivery_wake::arm_event(&root, supervisor, task, "ci_completed", filter, true).unwrap();
            write("checks.json", serde_json::json!({"check_runs": [{"id": 2, "name": "CI", "status": "completed",
                "conclusion": "success", "check_suite": {"id": 7}}]}));
        } else {
            assert!(observed.ci_rearms.is_empty());
            assert_eq!(wakes.len(), 3);
            assert!(wakes.iter().all(|wake| wake.runs[0].run_attempt == 2));
            assert!(log.lines().skip(before).any(|line| line.contains("If-None-Match: empty")));
            assert!(log.lines().skip(before).any(|line| line.contains(&shas[0])));
            break;
        }
    }
    assert_eq!(reached, 2, "both watch kinds must progress past the empty and failed SHAs");

    // Same repository and credential, independent factory sessions. Register
    // before the shared listing. The 22 listed completions fit in one burst.
    let repo = env.home().join("shared");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["remote", "add", "origin", "https://github.com/org/repo.git"]);
    let shared_root = crate::store::init_cas_dir(&repo).unwrap();
    let subscriptions = crate::store::open_reminder_store(&shared_root).unwrap();
    let subscribe = |session: &str, tip: &str| {
        subscriptions.create(session, None, "watch", cas_store::ReminderTriggerType::Event,
            None, Some("ci_completed"), Some(&serde_json::json!({"sha": tip})), 0, Some(session)).unwrap();
    };
    let session_wakes = |session: &str| read_github(&shared_root, &repo, session,
        &BTreeSet::new(), &BTreeSet::new(), &BTreeSet::new(), &BTreeSet::new(),
        &Default::default()).unwrap().ci_wakes.0;
    for n in 0..27 {
        let session = match n { 0..22 => "listed", 22 => "unrelated", _ => "rest" };
        subscribe(session, &format!("{:040x}", 5000 + n));
    }
    for session in ["first", "second"] {
        subscribe(session, sha);
    }
    env.set("CAS_TEST_GH_BUDGET_NOW", "3000");
    age_gh_cache(env.home(), 30);
    let start = calls();
    assert_eq!(crate::gh_budget::background_slots(), 30);
    let listed = session_wakes("listed");
    assert_eq!(listed.len(), 22, "last listed wake in the first poll");
    assert_eq!(calls() - start, 23, "one page and 22 checks");
    for session in ["first", "second"] {
        let wakes = session_wakes(session);
        assert_eq!(wakes.len(), 1);
        assert_eq!(wakes[0].runs[0].run_attempt, 2);
        assert_eq!(calls() - start, 25, "both sessions share one off-page read and one check");
    }
    assert_eq!(session_wakes("unrelated").len(), 1);
    assert_eq!(session_wakes("rest").len(), 4);
    assert_eq!(crate::gh_budget::background_slots(), 0);
    assert_eq!(session_wakes("second").len(), 1, "cache hits still pass with no slots");
    assert_eq!(session_wakes("listed").len(), 22);
    assert_eq!(calls() - start, 30);

    // One slot admits the listed check but cannot start the off-page pair.
    // That pair must keep its turn even though the listed check succeeded.
    for n in 5000..5008 {
        subscribe("eight", &format!("{n:040x}"));
    }
    subscribe("mixed", sha);
    subscribe("mixed", &format!("{:040x}", 5008));
    for tick in 1..=2 {
        env.set("CAS_TEST_GH_BUDGET_NOW", (3000 + 30 * tick).to_string());
        age_gh_cache(env.home(), 30);
        let before = calls();
        let earlier = session_wakes("eight");
        let later = session_wakes("mixed");
        if tick == 1 {
            assert_eq!((earlier.len(), later.len()), (8, 1));
            assert_ne!(later[0].condition.sha, *sha);
            assert_eq!(calls() - before, 10);
        } else {
            assert!(later.iter().any(|wake| wake.condition.sha == *sha));
            assert!(calls() - before <= 10);
        }
    }

    // No cache aging here. A later subscriber needs a page, a SHA and
    // checks observed in that order, even if everything on disk is green.
    let start = calls();
    env.set("CAS_TEST_GH_BUDGET_NOW", "3090");
    write("by-sha.json", run(3, "in_progress"));
    subscribe("rerun", sha);
    assert!(session_wakes("rerun").is_empty());
    assert_eq!(calls() - start, 2, "new subscription revalidates the page and SHA");
    write("by-sha.json", run(3, "completed"));
    write("checks.json", serde_json::json!({"check_runs": [{"id": 3, "name": "CI", "status": "in_progress",
        "conclusion": null, "check_suite": {"id": 7}}]}));
    subscribe("checking", sha);
    assert!(session_wakes("checking").is_empty());
    assert_eq!(calls() - start, 5, "old checks cannot settle attempt 3");
    assert!(session_wakes("first").is_empty());
    assert_eq!(calls() - start, 5, "another daemon keeps the revalidated checks");
    assert_eq!(crate::gh_budget::usage(Duration::from_secs(3600), 10).refused, 0);

    // Force the locked reservation to fail after the initial slot estimate.
    // The cached first check still passes. The second gets the next turn.
    let first = format!("{:040x}", 5000);
    let second = format!("{:040x}", 5001);
    subscribe("pair", &first);
    subscribe("pair", &second);
    subscribe("warm", &first);
    assert_eq!(session_wakes("warm").len(), 1);
    let stamp = env.home().join(".cas/gh-background.next");
    let saved = std::fs::read(&stamp).unwrap();
    std::fs::write(&stamp, "unavailable").unwrap();
    let before = calls();
    let pair = session_wakes("pair");
    assert_eq!(pair.len(), 1);
    assert_eq!(pair[0].condition.sha, first);
    assert_eq!(calls(), before);
    std::fs::write(stamp, saved).unwrap();
    age_gh_cache(env.home(), 30);
    let pair = session_wakes("pair");
    assert_eq!(pair.len(), 2);
    assert_eq!(pair[0].condition.sha, second);
    assert!(crate::gh_budget::stored_check_runs("org/repo", &first).is_some());
    env.set("CAS_TEST_GH_BUDGET_NOW", "3120");
    crate::gh_budget::invalidate(&recent_runs_key("org/repo"));
    assert_eq!(session_wakes("unrelated").len(), 1);
    assert!(crate::gh_budget::stored_check_runs("org/repo", &first).is_none(),
        "a listed SHA is fenced even when this session never selects it");

    // Keep the order fixed as the burst drains. The first session has
    // listed checks and empty off-page reads, including conditional 304s.
    for tip in &shas[1..9] {
        subscribe("listed", tip);
    }
    let mut visits = [0, 0];
    let mixed_start = calls();
    for tick in 0..6 {
        env.set("CAS_TEST_GH_BUDGET_NOW", (4000 + 30 * tick).to_string());
        age_gh_cache(env.home(), 30);
        assert!(!session_wakes("listed").is_empty());
        let after_first = calls();
        assert!(session_wakes("first").is_empty());
        visits[0] += usize::from(calls() == after_first + 2);
        visits[1] += session_wakes("unrelated").len();
        assert!(calls() - mixed_start <= 30 + tick * 10);
    }

    // Park between the start and finish of a rerun. The previous verdict
    // would suppress the delivery watch, leaving only the explicit reminder.
    env.set("CAS_TEST_GH_BUDGET_NOW", "5000");
    age_gh_cache(env.home(), 30);
    let green = serde_json::json!({"check_runs": [{"id": 3, "name": "Tests", "status": "completed",
        "conclusion": "success", "check_suite": {"id": 7}}]});
    write("checks.json", green);
    assert_eq!(session_wakes("first").len(), 1);
    write("by-sha.json", run(4, "in_progress"));
    write("checks.json", serde_json::json!({"check_runs": [{"id": 4, "name": "Tests", "status": "in_progress",
        "conclusion": null, "check_suite": {"id": 7}}]}));
    crate::gh_budget::invalidate(&recent_runs_key("org/repo"));
    assert!(session_wakes("first").is_empty());
    let stale = crate::gh_budget::stored_check_runs("org/repo", sha).is_some();
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\non: push\n").unwrap();
    owner.factory_session = Some("first".into());
    crate::store::open_agent_store(&shared_root).unwrap().register(&owner).unwrap();
    let mut parked = cas_types::Task::new("cas-rerun".into(), "Park during rerun".into());
    parked.status = cas_types::TaskStatus::AwaitingMerge;
    parked.delivery_mode = cas_types::DeliveryMode::PushBranch;
    parked.assignee = Some(owner.id.clone());
    parked.deliverables.factory_branch_anchor = Some(sha.clone());
    parked.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(), target_branch: "main".into(),
    });
    crate::store::open_task_store_local(&shared_root).unwrap().add(&parked).unwrap();
    let state = crate::factory_delivery_wake::arm_task_with_ci_state(&shared_root, &parked, &owner.id).unwrap();
    write("by-sha.json", run(4, "completed"));
    write("checks.json", serde_json::json!({"check_runs": [{"id": 4, "name": "Tests", "status": "completed",
        "conclusion": "success", "check_suite": {"id": 7}}]}));
    age_gh_cache(env.home(), 30);
    let current = session_wakes("first");
    assert!(visits.iter().all(|count| *count >= 3) && !stale && state == Some("pending") && current.len() == 2,
        "later session visits {visits:?}, old checks visible {stale}, park {state:?}, wakes {}", current.len());
    assert!(current.iter().all(|wake| wake.runs[0].run_attempt == 4));
    let prompts = crate::store::open_prompt_queue_store(&shared_root).unwrap();
    let agents = std::collections::HashMap::from([(owner.id, "supervisor".into()), ("first".into(), "other".into())]);
    for wake in current.iter().chain(&current) {
        queue_and_events::fire_reminder(&wake.reminder, &subscriptions, &None, &Some(prompts.clone()),
            "first", "supervisor", &agents, Some(&queue_and_events::ReminderTriggerContext::ci(wake)), &shared_root);
    }
    assert_eq!(prompts.peek_all(10).unwrap().len(), 2);
    assert!(session_wakes("first").is_empty());
    parked.deliverables.green_merge_commit = Some("f".repeat(40));
    crate::store::open_task_store_local(&shared_root).unwrap().update(&parked).unwrap();

    // Standing merge retries share pending checks between polls. Repeating
    // these ten checks would consume the entire 30-second refill.
    use crate::factory_ci_retry::{CiStatus, Retry};
    let mut retries = Vec::new();
    let mut page = others;
    for n in 0..10 {
        git(&repo, &["-c", "user.name=CI", "-c", "user.email=ci@example.test",
            "commit", "-qm", &format!("retry {n}"), "--allow-empty"]);
        let tip = git_output(&repo, &["rev-parse", "HEAD"]);
        retries.push(Retry {
            task: format!("cas-retry-{n}"), worktree: "fixture".into(), branch: "factory/x".into(),
            sha: tip.clone(), ci_sha: tip.clone(), target: tip.clone(), repo: repo.clone(),
            supervisor: "supervisor".into(), session: "retry".into(), force: false, allow_trunk: false,
            cleanup: None, armed_at: None, delivery: None, ci_rerun: vec![], fast_lane: false, gate_hold: None, unparked: None,
        });
        let tests = serde_json::json!({"id": 2000+n, "run_attempt": 1, "name": "Tests", "head_branch": "factory/x",
            "head_sha": tip, "html_url": "https://github.test/runs/x", "status": "in_progress",
            "conclusion": null, "event": "push", "check_suite_id": 2000+n});
        let lint = serde_json::json!({"id": 4000+n, "run_attempt": 1, "name": "Lint", "head_branch": "factory/x",
            "head_sha": tip, "html_url": "https://github.test/runs/y", "status": "completed",
            "conclusion": "success", "event": "push", "check_suite_id": 4000+n});
        write(&format!("{tip}.json"), serde_json::json!({"check_runs": [
            {"id": 3000+n, "name": "Tests", "status": "in_progress", "conclusion": null, "check_suite": {"id": 2000+n}},
            {"id": 6000+n, "name": "Lint", "status": "completed", "conclusion": "success", "check_suite": {"id": 4000+n}}
        ]}));
        if n == 0 {
            subscribe("retry", &tip);
            write("by-sha.json", serde_json::json!({"workflow_runs": [tests, lint]}));
        } else {
            page[n] = tests;
            page[10 + n] = lint;
        }
    }
    page[17]["status"] = "in_progress".into();
    page[17]["conclusion"] = serde_json::Value::Null;
    for target in agents.keys() {
        subscriptions.create_with_scope("first", Some(target), "listed", cas_store::ReminderTriggerType::Event,
            None, Some("ci_completed"), Some(&serde_json::json!({"sha": first})), 0, Some("retry"), None, true, None).unwrap();
    }
    write(&format!("{first}.json"), serde_json::json!({"check_runs": [{"id": 5000, "name": "Tests",
        "status": "completed", "conclusion": "success", "check_suite": {"id": 1000}}]}));
    for tick in 0..4 {
        env.set("CAS_TEST_GH_BUDGET_NOW", (6000 + tick * 30).to_string());
        age_gh_cache(env.home(), 30);
        if tick == 0 || tick == 2 {
            page[0]["status"] = serde_json::json!(if tick == 0 { "in_progress" } else { "completed" });
            page[0]["conclusion"] = if tick == 0 { serde_json::Value::Null } else { serde_json::json!("success") };
            write("runs.json", serde_json::json!({"workflow_runs": page}));
            std::fs::write(dir.join("page-tag"), format!("page-{tick}")).unwrap();
        }
        let before = calls();
        for retry in &retries {
            assert_eq!(crate::factory_build_routing::Application.ci_status(&shared_root, retry), CiStatus::Pending);
        }
        assert_eq!(calls() - before, if tick == 0 { 10 } else { 0 }, "standing reads at tick {tick}");
        let before = calls();
        let wakes = session_wakes("retry");
        assert_eq!(calls() - before, if tick == 2 { 3 } else { 2 }, "page, off-page and any completion at tick {tick}");
        assert_eq!(wakes.len(), if tick == 2 { 2 } else { 0 });
        for wake in wakes.iter().chain(&wakes) {
            queue_and_events::fire_reminder(&wake.reminder, &subscriptions, &None, &Some(prompts.clone()),
                "retry", "supervisor", &agents, Some(&queue_and_events::ReminderTriggerContext::ci(wake)), &shared_root);
        }
        if tick > 0 {
            for retry in &retries {
                let key = crate::gh_budget::check_runs_key("org/repo", &retry.sha, "github.com");
                assert!(crate::gh_budget::remembered(&key, Duration::from_secs(20)).is_none());
            }
        }
    }
    assert_eq!(prompts.peek_all(10).unwrap().len(), 4);
    let checks = std::fs::read(dir.join(format!("{}.json", retries[1].sha))).unwrap();
    let mut mixed: serde_json::Value = serde_json::from_slice(&checks).unwrap();
    mixed["check_runs"][1]["conclusion"] = "failure".into();
    crate::gh_budget::remember(&crate::gh_budget::check_runs_key("org/repo", &retries[1].sha, "github.com"),
        &serde_json::to_vec(&mixed).unwrap());
    let (tests, lint) = page.split_at_mut(10);
    tests[2]["run_attempt"] = 2.into();
    lint[3]["run_attempt"] = 2.into();
    tests[4].as_object_mut().unwrap().remove("run_attempt");
    lint[5]["id"] = tests[5]["id"].clone();
    lint[6]["check_suite_id"] = tests[6]["check_suite_id"].clone();
    tests[7]["status"] = "completed".into();
    tests[7]["conclusion"] = "success".into();
    lint[8]["conclusion"] = "failure".into();
    write("runs.json", serde_json::json!({"workflow_runs": page}));
    std::fs::write(dir.join("page-tag"), "changed").unwrap();
    let mut off: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("by-sha.json")).unwrap()).unwrap();
    off["workflow_runs"][0]["run_attempt"] = serde_json::json!(2);
    write("by-sha.json", off);
    crate::gh_budget::invalidate(&ci_cache_key(&format!("runs-by-sha org/repo {}", retries[0].sha)));
    age_gh_cache(env.home(), 30);
    assert!(session_wakes("retry").is_empty());
    for (index, retry) in retries.iter().enumerate() {
        assert_eq!(crate::gh_budget::stored_check_runs("org/repo", &retry.sha).is_some(), index == 9, "retry {index}");
    }
}
