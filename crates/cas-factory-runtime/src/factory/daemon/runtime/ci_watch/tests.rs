use std::cell::Cell;

use cas_store::SqlitePromptQueueStore;

use super::*;
use crate::test_env_guard::TestEnvGuard;

fn age_gh_cache(home: &Path, seconds: u64) {
    let aged = std::time::SystemTime::now() - Duration::from_secs(seconds);
    for entry in std::fs::read_dir(home.join(".cas/gh-cache")).unwrap() {
        std::fs::File::options().write(true).open(entry.unwrap().path()).unwrap().set_modified(aged).unwrap();
    }
}

struct FakeTransport {
    runs: Vec<CiRun>,
    pulls: Vec<MergeQueuePullRequest>,
    delivery_pulls: Vec<DeliveryPullRequest>,
    job: String,
    log: Option<String>,
    calls: Cell<u8>,
}

/// Exercise the daemon's listing, shared check cache, retry and both failure relays.
pub async fn relay_failed_run(root: &Path, session: &str, request: &crate::factory_ci_retry::Retry) {
    let read = || {
        let transport = GhCiTransport::from_project(&request.repo)?;
        // Each fixture update represents the next poll. Refresh only the listing.
        let runs = &transport.page(SystemTime::now())?.runs;
        let mut delivery = super::super::merge_queue_ejection::awaiting_merge_deliveries(root)
            .into_iter().find(|delivery| delivery.task_id == request.task).unwrap();
        delivery.pr_number = Some(659);
        let pull = armed_pull(659, &request.branch, &request.sha, true, "2026-08-31T20:31:00Z");
        let mut poll = GithubPoll::default();
        poll.failures = collect_failures(&transport, &BTreeSet::from([request.branch.clone()]))?;
        poll.queue_poll.pr_lane_failures = collect_pr_lane_failures(&transport, &[delivery], &[pull], runs)?;
        Ok::<_, CiWatchError>(poll)
    };
    let poll = read().unwrap();
    crate::factory_ci_retry::retry_pending(root, session).await.unwrap();
    assert_eq!(poll.failures.len(), 1);
    assert_eq!(poll.queue_poll.pr_lane_failures.len(), usize::from(poll.failures[0].failing_job == REQUIRED_PR_LANE_CHECK));
    super::super::lifecycle::persist_ci_watch_results(
        root, session, vec![], vec![], poll.queue_poll.pr_lane_failures, poll.failures,
    );
}

impl CiTransport for FakeTransport {
    fn completed_runs(&self) -> Result<Vec<CiRun>, CiWatchError> {
        Ok(self.runs.clone())
    }
    fn failing_job(&self, _: u64) -> Result<Option<String>, CiWatchError> {
        self.calls.set(self.calls.get() + 1);
        Ok(Some(self.job.clone()))
    }
    fn failed_log(&self, _: u64) -> Result<Option<String>, CiWatchError> {
        Ok(self.log.clone())
    }
    fn merge_queue_pull_requests(&self) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> {
        Ok(self.pulls.clone())
    }
    fn delivery_pull_requests(
        &self,
        _: &str,
    ) -> Result<Vec<DeliveryPullRequest>, CiWatchError> {
        Ok(self.delivery_pulls.clone())
    }
    fn runs_for_sha(&self, sha: &str) -> Result<Vec<CiRun>, CiWatchError> {
        Ok(self.runs.iter().filter(|run| run.head_sha == sha).cloned().collect())
    }
    fn pending_merge_group_run(&self, pr_number: u64) -> Result<Option<u64>, CiWatchError> {
        Ok(pending_queue_run(&self.runs, pr_number))
    }
}

// app-test #[test]
pub fn cas_cd42_reuses_actual_poll_records_without_inventing_missing_pr_urls() {
    let mut unknown_url = pull(42, "epic/release", true, "2026-10-16T12:00:00Z");
    unknown_url.url = None;
    let transport = FakeTransport {
        runs: Vec::new(), pulls: vec![unknown_url], delivery_pulls: Vec::new(),
        job: "unused".into(), log: None, calls: Cell::new(0),
    };
    let poll = collect_tracked_merge_queue_ejections(
        &transport, &[], &[], &BTreeSet::new(), &BTreeSet::new(), &BTreeSet::new(),
    ).unwrap();
    let prs = poll.observed_prs.unwrap();
    assert_eq!(prs.len(), 1);
    assert_eq!(prs[0].head_sha, "deadbeef");
    assert!(prs[0].in_merge_queue);
    assert!(prs[0].url.is_none());
    assert_eq!(transport.calls.get(), 0, "inventory must not add detail lookups");
}

/// cas-0f05: GitHub's runs for fba7a3365 (push, merge_group and
/// scheduled), recorded 2026-10-14 and trimmed to the fields read.
const FIXTURE_SHA: &str = "fba7a3365eb0cb6403be9d708e8f03151fc42054";

/// The recorded runs, with the push `CI` run set to `status`/`conclusion`.
fn recorded_runs(status: &str, conclusion: Option<&str>) -> FakeTransport {
    let page: RunsResponse =
        serde_json::from_str(include_str!("../fixtures/ci-runs-fba7a336.json")).unwrap();
    let mut runs = page.workflow_runs;
    for run in runs.iter_mut().filter(|run| run.name == "CI" && run.event == "push") {
        run.status = status.to_string();
        run.conclusion = conclusion.map(str::to_string);
    }
    FakeTransport {
        runs,
        pulls: Vec::new(),
        delivery_pulls: Vec::new(),
        job: String::new(),
        log: None,
        calls: Cell::new(0),
    }
}

fn ci_completed(workflow: Option<&str>) -> CiCompleted {
    parse_ci_completed(&serde_json::json!({"sha": FIXTURE_SHA, "workflow": workflow})).unwrap()
}

// app-test #[test]
pub fn ci_completed_is_pending_until_every_run_completes() {
    let running = recorded_runs("in_progress", None);
    assert!(ci_completed_runs(&running, &ci_completed(None)).unwrap().is_none());
    assert!(ci_completed_runs(&running, &ci_completed(Some("CI"))).unwrap().is_none());
    // No runs yet for a just-pushed commit: pending, not vacuously done.
    let other = CiCompleted { sha: "0".repeat(40), workflow: None };
    assert!(ci_completed_runs(&running, &other).unwrap().is_none());

    let done = recorded_runs("completed", Some("success"));
    let runs = ci_completed_runs(&done, &ci_completed(None))
        .unwrap()
        .expect("all recorded runs completed");
    assert!(runs.iter().all(|run| run.event != "schedule"));
    assert!(runs.iter().any(|run| run.event == "merge_group"));
}

// app-test #[test]
pub fn same_sha_rerun_arms_a_new_completion_once_cas_f16b() {
    use super::super::queue_and_events::{self, ReminderTriggerContext};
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
        let candidates = queue_and_events::ci_completed_candidates(&root, "rerun-session");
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
    assert!(queue_and_events::ci_completed_candidates(&root, "rerun-session").is_empty());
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
            let candidates = queue_and_events::ci_completed_candidates(&root, "rerun-session");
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

// app-test #[test]
pub fn replaced_delivery_ci_watch_ends_but_explicit_reminder_stays_cas_33fb() {
    use super::super::queue_and_events;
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
    let candidates = || queue_and_events::ci_completed_candidates(&root, "replaced-session");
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
// app-test #[test]
pub fn delivery_wake_arms_no_ci_watch_that_cannot_fire_cas_be96() {
    use super::super::queue_and_events;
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
        collect_ci_wakes(&github, &queue_and_events::ci_completed_candidates(&root, "be96"));
    }
    assert_eq!(github.0.get(), 0);
    std::fs::write(project.join(".github/workflows/ci.yml"), "name: CI # lane\non: push\n").unwrap();
    assert_eq!(arm("cas-be96-merged", &merged), 0, "already on the target");
    assert_eq!(arm("cas-be96-parked", &parked), 1);
    // A watch already armed for a workflow the repo lacks is never probed.
    crate::factory_delivery_wake::arm_event(&root, &owner, "cas-be96-parked", "ci_completed",
        &serde_json::json!({"sha": parked, "workflow": "main-build"}), false).unwrap();
    let probed: Vec<_> = queue_and_events::ci_completed_candidates(&root, "be96").into_iter()
        .map(|(_, condition)| condition.workflow).collect();
    assert_eq!(probed, [Some("CI".to_string()), Some("CI".to_string())], "main-build is never probed");
}

/// cas-0bc1 (soundwave and prowl, Nov 22): each pending `ci_completed`
/// reminder and each parked delivery cost one run read per commit per 30 s
/// poll, and exhausted the shared quota (4,319 core calls an hour). Forty
/// commits over ten polls cost one run list a poll. When the page no
/// longer covers them, the same watches share the background allowance.
// app-test #[test]
pub fn parked_commits_cost_one_run_list_a_poll_not_one_read_each_cas_0bc1() {
    use super::super::queue_and_events;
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
            let candidates = queue_and_events::ci_completed_candidates(&root, "bc1");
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

/// cas-e845 / cas-ae6a: `ci_completed` waits only while a check-run of the
/// selected runs is still running. A check cancelled with no rerun at the
/// SHA, or any failed check, settles the wake. Driven through the real
/// gh transport (runs + check-runs) with check_suite ids in the fixtures.
// app-test #[test]
pub fn ci_completed_settles_on_check_runs_through_gh_cas_ae6a() {
    let sha = "39612776866aaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let check = |id: u64, name: &str, suite: u64, status: &str, conclusion: Option<&str>| {
        serde_json::json!({"id": id, "name": name, "status": status,
            "conclusion": conclusion, "check_suite": {"id": suite}})
    };
    // A queued job of an unselected suite never holds the wake.
    let other_suite = check(90, "watchdog", 999, "queued", None);
    let incident = |second_cancel: Option<&str>| -> Vec<serde_json::Value> {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../../../cas-cli/tests/fixtures/ci_displaced_job/run-47460159236-check-runs.json"
        )).unwrap();
        let mut checks = fixture["check_runs"].as_array().unwrap().clone();
        for check in &mut checks {
            check["check_suite"]["id"] = 7.into();
            if check["name"].as_str() == second_cancel {
                check["conclusion"] = "cancelled".into();
            }
        }
        checks
    };
    let rows: [(&str, &str, Vec<serde_json::Value>, Option<&str>); 6] = [
        (
            "a displaced job does not change GitHub's cancelled conclusion",
            "cancelled",
            incident(None),
            Some("cancelled"),
        ),
        (
            "a second cancelled job keeps the run cancelled (cas-7dd2d)",
            "cancelled",
            incident(Some("Full lane / Scoped Validation (fast)")),
            Some("cancelled"),
        ),
        (
            "a completed run with an in_progress job still waits (cas-e845)",
            "success",
            vec![
                check(1, "Classify CI diff", 7, "completed", Some("success")),
                check(2, "Scoped Validation (fast)", 7, "in_progress", None),
            ],
            None,
        ),
        (
            "a run cancelled with no rerun wakes as cancelled",
            "cancelled",
            vec![
                check(1, "Classify CI diff", 7, "completed", Some("cancelled")),
                check(2, "Scoped Validation (fast)", 7, "completed", Some("cancelled")),
            ],
            Some("cancelled"),
        ),
        (
            "one failed and one cancelled check wakes as failure",
            "failure",
            vec![
                check(1, "Scoped Validation (fast)", 7, "completed", Some("failure")),
                check(2, "Docs Lint", 7, "completed", Some("cancelled")),
            ],
            Some("failure"),
        ),
        (
            "a cancelled check whose rerun is running still waits",
            "success",
            vec![
                check(1, "Scoped Validation (fast)", 7, "completed", Some("cancelled")),
                check(5, "Scoped Validation (fast)", 7, "in_progress", None),
            ],
            None,
        ),
    ];
    for (name, run_conclusion, mut checks, expected) in rows {
        checks.push(other_suite.clone());
        let temp = tempfile::TempDir::new().unwrap();
        let runs = serde_json::json!({"workflow_runs": [{"id": 39612776866_u64, "name": "CI",
            "head_branch": "factory/x", "head_sha": sha,
            "html_url": "https://github.test/runs/39612776866", "status": "completed",
            "conclusion": run_conclusion, "event": "push", "check_suite_id": 7}]});
        std::fs::write(temp.path().join("runs.json"), runs.to_string()).unwrap();
        let checks = serde_json::json!({"check_runs": checks});
        std::fs::write(temp.path().join("checks.json"), checks.to_string()).unwrap();
        let gh = temp.path().join("gh");
        crate::test_paths::warm_stub(
            &gh,
            &format!(
                "#!/bin/sh\ncase \"$4\" in\nrepos/org/repo/actions/runs) cat '{dir}/runs.json' ;;\nrepos/org/repo/commits/{sha}/check-runs) cat '{dir}/checks.json' ;;\n*) exit 97 ;;\nesac\n",
                dir = temp.path().display(),
            ),
        );
        let transport = GhCiTransport {
            repo: "org/repo".to_string(),
            cwd: temp.path().to_path_buf(),
            gh_binary: gh,
            completed: Default::default(),
            recent: Default::default(),
        };
        let condition = CiCompleted { sha: sha.to_string(), workflow: Some("CI".to_string()) };
        let runs = ci_completed_runs(&transport, &condition).unwrap();
        assert_eq!(runs.as_deref().map(ci_outcome), expected, "{name}");
    }
}

// app-test #[test]
pub fn ci_completed_carries_a_failure_conclusion() {
    let failed = recorded_runs("completed", Some("failure"));
    let runs = ci_completed_runs(&failed, &ci_completed(Some("CI"))).unwrap().unwrap();
    assert!(runs.iter().any(|run| run.conclusion.as_deref() == Some("failure")));
}

// app-test #[test]
pub fn ci_completed_filter_needs_the_full_sha() {
    assert!(parse_ci_completed(&serde_json::json!({"sha": "fba7a3365"})).is_err());
    assert!(parse_ci_completed(&serde_json::json!({"workflow": "CI"})).is_err());
}

/// One watcher interval plus one daemon refresh tick plus the bounded
/// origin, run-list and (cas-e845) check-runs `gh` calls stay inside the
/// 60 s contract.
// app-test #[test]
pub fn ci_completed_wakes_within_a_minute() {
    let tick = super::super::lifecycle::DAEMON_REFRESH_INTERVAL;
    let worst = CI_WAKE_INTERVAL + tick + 3 * GH_CALL_TIMEOUT;
    assert!(worst <= Duration::from_secs(60), "{worst:?}");
}

fn run(branch: &str, conclusion: Option<&str>) -> CiRun {
    run_with(branch, "deadbeef", 42, conclusion)
}

fn run_with(branch: &str, head_sha: &str, id: u64, conclusion: Option<&str>) -> CiRun {
    CiRun {
        id,
        run_attempt: 1,
        workflow_id: None,
        created_at: None,
        updated_at: None,
        name: "CI".to_string(),
        head_branch: branch.to_string(),
        head_sha: head_sha.to_string(),
        html_url: format!("https://github.test/org/repo/actions/runs/{id}"),
        status: "completed".to_string(),
        conclusion: conclusion.map(str::to_string),
        event: "push".to_string(),
        check_suite_id: None,
    }
}

fn pull(number: u64, branch: &str, queued: bool, updated_at: &str) -> MergeQueuePullRequest {
    MergeQueuePullRequest {
        url: Some(format!("https://github.com/acme/widgets/pull/{number}")),
        number,
        head_branch: branch.to_string(),
        head_sha: "deadbeef".to_string(),
        is_in_merge_queue: queued,
        updated_at: updated_at.to_string(),
        auto_merge_request: None,
        status_check_rollup: None,
        removals: None,
    }
}

fn armed_pull(
    number: u64,
    branch: &str,
    head_sha: &str,
    queued: bool,
    updated_at: &str,
) -> MergeQueuePullRequest {
    MergeQueuePullRequest {
        url: Some(format!("https://github.com/acme/widgets/pull/{number}")),
        number,
        head_branch: branch.to_string(),
        head_sha: head_sha.to_string(),
        is_in_merge_queue: queued,
        updated_at: updated_at.to_string(),
        auto_merge_request: Some(AutoMergeRequest { enabled_at: None }),
        status_check_rollup: Some(StatusCheckRollup {
            state: "SUCCESS".to_string(),
        }),
        removals: None,
    }
}

fn delivery_pull(
    number: u64,
    branch: &str,
    head_sha: &str,
    merged_at: Option<&str>,
    merge_commit: Option<&str>,
) -> DeliveryPullRequest {
    DeliveryPullRequest {
        number,
        head_branch: branch.to_string(),
        head_sha: head_sha.to_string(),
        state: if merged_at.is_some() {
            "MERGED".to_string()
        } else {
            "OPEN".to_string()
        },
        merged_at: merged_at.map(str::to_string),
        merge_commit: merge_commit.map(|oid| DeliveryMergeCommit {
            oid: oid.to_string(),
        }),
    }
}

// app-test #[test]
pub fn merged_delivery_pr_observation_carries_pr_and_merge_commit() {
    let delivery = AwaitingMergeDelivery {
        task_id: "cas-7ea6".to_string(),
        worker: "calm-octopus-51".to_string(),
        branch: "factory/calm-octopus-51".to_string(),
        branch_tip: Some("worker-tip".to_string()),
        pr_number: None,
    };
    let transport = FakeTransport {
        runs: Vec::new(),
        pulls: Vec::new(),
        delivery_pulls: vec![delivery_pull(
            932,
            &delivery.branch,
            "worker-tip",
            Some("2026-09-21T12:00:00Z"),
            Some("merge-tip"),
        )],
        job: String::new(),
        log: None,
        calls: Cell::new(0),
    };

    let observations =
        collect_delivery_pr_observations(&transport, std::slice::from_ref(&delivery)).unwrap();
    assert_eq!(observations.len(), 1);
    assert_eq!(observations[0].pr_number, 932);
    assert_eq!(observations[0].merge_commit.as_deref(), Some("merge-tip"));
}

#[cfg(unix)]
// app-test #[test]
pub fn ci_watch_moved_origin_ignores_upstream_cas_28c8() {
    let mut env = TestEnvGuard::new();
    let temp = tempfile::TempDir::new().unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["remote", "add", "origin", "git@github.com:pippenz/cas.git"],
        vec![
            "remote",
            "add",
            "upstream",
            "https://github.com/codingagentsystem/cas.git",
        ],
    ] {
        assert!(
            Command::new("git")
                .current_dir(temp.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let gh = temp.path().join("gh");
    crate::test_paths::warm_stub(
        &gh,
        "#!/bin/sh\ncase \"$1 $2 $3\" in\n'repo view pippenz/cas') printf '%s' '{\"nameWithOwner\":\"Richards-LLC/cassy\"}' ;;\n'api -X GET') [ \"$4\" = 'repos/Richards-LLC/cassy/actions/runs' ] || exit 97; printf '%s' '{\"workflow_runs\":[]}' ;;\n*) exit 98 ;;\nesac\n",
    );
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    let transport = GhCiTransport::from_project(temp.path()).unwrap();
    assert_eq!(transport.repo, "Richards-LLC/cassy");
    assert!(transport.completed_runs().unwrap().is_empty());
}

/// cas-5a84: main's run 46933146451 went red at 17:33:51Z and was first
/// acted on 55 min later. A status-filtered listing that still shows only
/// the green run before it must not hide the red one.
#[cfg(unix)]
// app-test #[test]
pub fn main_red_is_seen_on_the_first_poll_cas_5a84() {
    let temp = tempfile::TempDir::new().unwrap();
    let run = |id: u64, sha: &str, conclusion: &str| serde_json::json!({"id": id, "name": "CI",
        "head_branch": "main", "head_sha": sha, "html_url": format!("https://github.test/runs/{id}"),
        "status": "completed", "conclusion": conclusion, "event": "push"});
    let red_sha = "dda5d3c1c1".repeat(4);
    let green = run(46932542324, &"b772d99e96".repeat(4), "success");
    let red = run(46933146451, &red_sha, "failure");
    let write = |name: &str, body: serde_json::Value| std::fs::write(temp.path().join(name), body.to_string()).unwrap();
    write("searched.json", serde_json::json!({"workflow_runs": [green.clone()]}));
    write("runs.json", serde_json::json!({"workflow_runs": [red, green]}));
    write("branch.json", serde_json::json!({"commit": {"sha": red_sha}}));
    write("jobs.json", serde_json::json!({"jobs": [{"name": "Fast Validation", "conclusion": "failure"}]}));
    let gh = temp.path().join("gh");
    crate::test_paths::warm_stub(&gh, &format!(
        "#!/bin/sh\ncase \"$4\" in\nrepos/org/repo/actions/runs) case \"$*\" in *status=completed*) cat '{dir}/searched.json' ;; *) cat '{dir}/runs.json' ;; esac ;;\nrepos/org/repo/branches/main) cat '{dir}/branch.json' ;;\nrepos/org/repo/actions/runs/46933146451/jobs) cat '{dir}/jobs.json' ;;\n*) exit 97 ;;\nesac\n",
        dir = temp.path().display(),
    ));
    let transport = GhCiTransport {
        repo: "org/repo".to_string(), cwd: temp.path().to_path_buf(), gh_binary: gh,
        completed: Default::default(), recent: Default::default(),
    };
    let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()])).unwrap();
    assert_eq!(failures.iter().map(|failure| failure.run_id).collect::<Vec<_>>(), [46933146451]);
}

// app-test #[test]
pub fn gh_delivery_pull_request_query_parses_stubbed_gh_output() {
    let temp = tempfile::TempDir::new().unwrap();
    let gh = temp.path().join("gh");
    crate::test_paths::warm_stub(
        &gh,
        "#!/bin/sh\nprintf '%s' '{\"data\":{\"repository\":{\"pr0\":{\"nodes\":[{\"number\":932,\"headRefName\":\"factory/calm-octopus-51\",\"headRefOid\":\"worker-tip\",\"state\":\"MERGED\",\"mergedAt\":\"2026-09-21T12:00:00Z\",\"mergeCommit\":{\"oid\":\"merge-tip\"}}]}}}}'\n",
    );
    let transport = GhCiTransport {
        repo: "org/repo".to_string(),
        cwd: temp.path().to_path_buf(),
        gh_binary: gh,
        completed: Default::default(),
        recent: Default::default(),
    };

    let pulls = transport
        .delivery_pull_requests("factory/calm-octopus-51")
        .unwrap();
    assert_eq!(pulls.len(), 1);
    assert_eq!(pulls[0].number, 932);
    assert_eq!(pulls[0].merge_commit.as_ref().unwrap().oid, "merge-tip");
}

/// cas-e722: a fail-fast queue run ends `cancelled`, as does a job its
/// `timeout-minutes` stopped; only the timeout's annotation is an infra
/// cause. A red test is a known flake when its open `flaky` issue saw it
/// fail in a run other than this PR's own queue runs.
// app-test #[test]
pub fn gh_reads_job_timeouts_and_known_flakes_cas_e722() {
    let temp = tempfile::TempDir::new().unwrap();
    let gh = temp.path().join("gh");
    crate::test_paths::warm_stub(&gh, &format!(
        "#!/bin/sh\ncase \"$2\" in -X) path=\"$4\" ;; *) path=\"$2\" ;; esac\ncat '{}/'\"$(printf '%s' \"$path\" | tr / _)\" || exit 97\n",
        temp.path().display(),
    ));
    let write = |path: &str, body: serde_json::Value| {
        std::fs::write(temp.path().join(path.replace('/', "_")), body.to_string()).unwrap()
    };
    const TIMEOUT: &str = "The job running on runner GitHub Actions 12 has exceeded the maximum execution time of 15 minutes.";
    write("repos/org/repo/actions/runs/9/jobs", serde_json::json!({"jobs": [
        {"id": 1, "name": "Rust Suite", "conclusion": "cancelled"},
        {"id": 2, "name": "suite archive build", "conclusion": "cancelled"}]}));
    write("repos/org/repo/check-runs/1/annotations", serde_json::json!([{"message": "The operation was canceled."}]));
    write("repos/org/repo/check-runs/2/annotations", serde_json::json!([{"message": TIMEOUT}]));
    let run = |id: u64, event: &str, branch: &str| serde_json::json!({"id": id, "head_branch": branch,
        "head_sha": "s", "html_url": "u", "status": "completed", "conclusion": "failure", "event": event});
    write("repos/org/repo/actions/runs", serde_json::json!({"workflow_runs": [
        run(100, "push", "main"), run(101, "merge_group", "gh-readonly-queue/main/pr-2667-a")]}));
    write("repos/org/repo/actions/runs/102", run(102, "merge_group", "gh-readonly-queue/main/pr-2700-b"));
    let flake = |name: &str, runner: &str, runs: &[&str]| serde_json::json!({"body": format!(
        "Observed runs\n\n<!-- cas-queue-flake: {} -->\n",
        serde_json::json!({"schema": 1, "runs": runs, "test": {"runner": runner, "binary": "cas-cli", "name": name}}),
    )});
    write("repos/org/repo/issues", serde_json::json!([
        flake("on_main", "rust", &["9", "100"]),
        flake("only_in_this_pr", "rust", &["9", "101"]),
        flake("in_another_queue_entry", "rust", &["102"]),
        flake("browser", "playwright", &["100"]),
    ]));
    let transport = GhCiTransport {
        repo: "org/repo".to_string(), cwd: temp.path().to_path_buf(), gh_binary: gh,
        completed: Default::default(), recent: Default::default(),
    };
    assert_eq!(transport.failed_job_annotations(9).unwrap(), [TIMEOUT]);
    let tests = ["on_main", "only_in_this_pr", "in_another_queue_entry", "browser", "unfiled"].map(str::to_string);
    assert_eq!(transport.known_flaky_tests(9, 2667, &tests).unwrap(), ["on_main", "in_another_queue_entry"]);
}

/// cas-503b: a test that failed, then passed on its one queue retry gets
/// one P0 deletion task, whichever runs saw it. Each run is read once;
/// a closed task is refiled only by a run newer than it.
// app-test #[test]
pub fn retry_passed_test_files_one_deletion_task_cas_503b() {
    use std::io::Write;
    const TEST: &str = "cas::integration_cli hub_clean_home_test::healthy_current_hub_with_unresolvable_public_url_keeps_its_pid";
    let temp = tempfile::TempDir::new().unwrap();
    let gh = temp.path().join("gh");
    crate::test_paths::warm_stub(&gh, &format!(
        "#!/bin/sh\ncase \"$2\" in -X) path=\"$4\" ;; *) path=\"$2\" ;; esac\ncat '{}/'\"$(printf '%s' \"$path\" | tr / _)\" || exit 97\n",
        temp.path().display(),
    ));
    let write = |path: &str, body: &[u8]| std::fs::write(temp.path().join(path.replace('/', "_")), body).unwrap();
    let run = |id: u64, event: &str, created: &str| serde_json::json!({"id": id, "name": "CI", "head_branch": "b",
        "head_sha": "s", "html_url": format!("https://github.com/org/repo/actions/runs/{id}"), "status": "completed",
        "conclusion": "success", "event": event, "created_at": created});
    write("repos/org/repo/actions/runs", serde_json::json!({"workflow_runs": [
        run(8, "merge_group", "2026-11-30T21:00:00Z"), run(7, "merge_group", "2026-11-30T20:00:00Z"),
        run(6, "push", "2026-11-30T19:00:00Z")]}).to_string().as_bytes());
    for (run_id, artifact) in [(8, 58), (7, 57)] {
        write(&format!("repos/org/repo/actions/runs/{run_id}/artifacts?per_page=100"), serde_json::json!({"artifacts": [
            {"id": artifact, "name": "retry-passed-rust-2", "size_in_bytes": 900, "expired": false},
            {"id": 1, "name": "queue-flakes-rust-2", "size_in_bytes": 9_000_000, "expired": false}]}).to_string().as_bytes());
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("retry-passed.json", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(serde_json::json!({"schema": 1, "run_id": run_id.to_string(), "shard": "2/3",
            "tests": [{"id": TEST, "log": "thread panicked: hub pid changed"}]}).to_string().as_bytes()).unwrap();
        write(&format!("repos/org/repo/actions/artifacts/{artifact}/zip"), &zip.finish().unwrap().into_inner());
    }
    let transport = GhCiTransport {
        repo: "org/repo".to_string(), cwd: temp.path().to_path_buf(), gh_binary: gh,
        completed: Default::default(), recent: Default::default(),
    };
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    let deletions = || store.list(None).unwrap().into_iter()
        .filter(|task| task.external_ref.as_deref() == Some(format!("flaky-test:{TEST}").as_str())).collect::<Vec<_>>();
    let lookups = super::super::merge_queue_ejection::FailedRunLookups::default();
    let flakes = lookups.retry_flakes(&transport);
    assert_eq!(flakes.iter().map(|flake| (flake.test.as_str(), flake.run_url.as_str())).collect::<Vec<_>>(), [
        (TEST, "https://github.com/org/repo/actions/runs/8"), (TEST, "https://github.com/org/repo/actions/runs/7")]);
    assert!(lookups.retry_flakes(&transport).is_empty(), "a run is read once");
    for _ in 0..2 {
        super::super::merge_queue_ejection::file_retry_flakes(&cas_dir, &flakes);
    }
    let [mut task] = deletions().try_into().unwrap();
    assert_eq!((task.title.as_str(), task.priority, task.task_type),
        (format!("Delete flaky test {TEST}").as_str(), cas_types::Priority::CRITICAL, cas_types::TaskType::Chore));
    task.status = cas_types::TaskStatus::Closed;
    store.update(&task).unwrap();
    super::super::merge_queue_ejection::file_retry_flakes(&cas_dir, &flakes);
    assert_eq!(deletions().len(), 1, "runs older than the closed task are covered by it");
    let later = RetryFlake { run_created: Some(chrono::Utc::now() + chrono::Duration::hours(1)), ..flakes[0].clone() };
    super::super::merge_queue_ejection::file_retry_flakes(&cas_dir, &[later]);
    assert_eq!(deletions().len(), 2, "a flake after the closed task is filed again");
}

/// cas-a9eb: 111 parked deliveries, nearly all train lanes that never get a
/// PR, were each looked up on every 60 s poll and tripped GitHub's secondary
/// limit. A poll now asks GitHub once for all of them, however many there
/// are and whatever a cache holds; a PR opening between polls is seen on the
/// next poll, and its merge on the one after.
// app-test #[test]
pub fn parked_deliveries_cost_one_pr_read_a_poll_however_many_cas_a9eb() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    let dir = env.home().join("gh");
    std::fs::create_dir_all(&dir).unwrap();
    let gh = dir.join("gh");
    // GitHub for this test: every read of PRs is one logged call; a batched
    // query answers each `h<i>=<branch>` variable as `pr<i>` from
    // `<branch with / as _>.json` (no PRs when absent).
    crate::test_paths::warm_stub(&gh, &r#"#!/bin/sh
echo "$1 $2" >> 'DIR/calls.log'
case "$1 $2" in
'pr list') echo '[]' ;;
'api graphql')
  out=''; sep=''
  for a in "$@"; do case "$a" in h[0-9]*=*)
    i=${a%%=*}; i=${i#h}; f="DIR/$(echo "${a#*=}" | tr / _).json"; nodes='[]'; [ -f "$f" ] && nodes=$(cat "$f")
    out="$out$sep\"pr$i\":{\"nodes\":$nodes}"; sep=,;; esac; done
  printf '{"data":{"repository":{%s}}}' "$out" ;;
*) exit 97 ;;
esac
"#.replace("DIR", &dir.display().to_string()));
    let pull = |branch: &str, state: &str| serde_json::json!([{"number": 9, "headRefName": branch, "headRefOid": "tip",
        "state": state, "mergedAt": (state == "MERGED").then_some("2026-11-23T01:00:00Z"),
        "mergeCommit": (state == "MERGED").then(|| serde_json::json!({"oid": "merge-tip"}))}]).to_string();
    let calls = || std::fs::read_to_string(dir.join("calls.log")).map_or(0, |log| log.lines().count());
    const PARKED: usize = 111;
    const POLLS: usize = 10;
    let deliveries: Vec<AwaitingMergeDelivery> = (0..PARKED).map(|n| AwaitingMergeDelivery {
        task_id: format!("cas-{n}"), worker: format!("w{n}"), branch: format!("factory/w{n}-cas-{n}"),
        branch_tip: None, pr_number: None,
    }).collect();
    let poll = || collect_delivery_pr_observations(&GhCiTransport {
        repo: "org/repo".to_string(), cwd: dir.clone(), gh_binary: gh.clone(),
        completed: Default::default(), recent: Default::default(),
    }, &deliveries).unwrap();

    let age = |seconds| age_gh_cache(env.home(), seconds);
    std::thread::scope(|scope| {
        for _ in 0..POLLS {
            scope.spawn(|| assert!(poll().is_empty()));
        }
    });
    assert_eq!(calls(), 1, "concurrent subscribers share the same {PARKED} branches");
    age(30);
    assert!(poll().is_empty());
    assert_eq!(calls(), 1, "empty discovery backs off across the fast wake tick");

    let lane = deliveries[7].branch.clone();
    std::fs::write(dir.join(format!("{}.json", lane.replace('/', "_"))), pull(&lane, "OPEN")).unwrap();
    age(60);
    let seen = poll();
    assert_eq!(seen.iter().map(|o| (o.task_id.as_str(), o.pr_number, o.merge_commit.as_deref())).collect::<Vec<_>>(), [("cas-7", 9, None)]);
    std::fs::write(dir.join(format!("{}.json", lane.replace('/', "_"))), pull(&lane, "MERGED")).unwrap();
    age(30);
    assert_eq!(poll().iter().map(|o| o.merge_commit.as_deref()).collect::<Vec<_>>(), [Some("merge-tip")]);
    assert_eq!(calls(), 3, "one refresh each for opening and merging PR 9");
}

// app-test #[test]
pub fn two_daemons_share_one_merge_queue_listing_per_repo_per_minute_cas_c24e() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    let temp = tempfile::TempDir::new().unwrap();
    let gh = temp.path().join("gh");
    let calls = temp.path().join("calls");
    crate::test_paths::warm_stub(
        &gh,
        &format!(
            "#!/bin/sh\necho x >> '{}'\nprintf '%s' '{{\"data\":{{\"repository\":{{\"pullRequests\":{{\"nodes\":[{{\"number\":5,\"headRefName\":\"epic/train\",\"headRefOid\":\"tip\",\"isInMergeQueue\":true,\"updatedAt\":\"2026-11-06T01:00:00Z\"}}]}}}}}}}}'\n",
            calls.display()
        ),
    );
    let daemon = || GhCiTransport {
        repo: "org/repo".to_string(),
        cwd: temp.path().to_path_buf(),
        gh_binary: gh.clone(),
        completed: Default::default(),
        recent: Default::default(),
    };
    for transport in [daemon(), daemon()] {
        let pulls = transport.merge_queue_pull_requests().unwrap();
        assert!(pulls[0].is_in_merge_queue);
    }
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
    let mut other = daemon();
    other.repo = "org/other".into();
    other.merge_queue_pull_requests().unwrap();
    env.set("GH_TOKEN", "different-fixture-account");
    daemon().merge_queue_pull_requests().unwrap();
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 3, "repo and credential changes both miss");
}

/// cas-2c0b8: the shared quota hit 0 three times on Dec 8, the run list
/// read by every daemon on every poll its top spender. Two daemons with a
/// subscriber each on one commit read GitHub once between them, and the
/// next poll of unchanged runs is a 304, which GitHub does not count.
// app-test #[test]
pub fn two_subscribers_on_one_sha_cost_one_fetch_and_a_304_costs_no_quota_cas_2c0b8() {
    use super::super::queue_and_events::{self, ReminderTriggerContext};
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    env.set("GH_HOST", "github.com");
    let dir = env.home().join("gh");
    std::fs::create_dir_all(&dir).unwrap();
    let sha = "2c0b8".repeat(8);
    std::fs::write(dir.join("runs.json"), serde_json::json!({"workflow_runs": [{"id": 7, "name": "CI",
        "head_branch": "factory/x", "head_sha": sha, "html_url": "https://github.test/runs/7", "status": "completed",
        "conclusion": "success", "event": "push", "check_suite_id": 7}]}).to_string()).unwrap();
    std::fs::write(dir.join("checks.json"), serde_json::json!({"check_runs": [{"id": 1, "name": "CI",
        "status": "completed", "conclusion": "success", "check_suite": {"id": 7}}]}).to_string()).unwrap();
    // GitHub as `gh api --include` shows it: an ETag per resource, and a
    // 304 on stdout and stderr, exit 1, for a matching If-None-Match.
    let gh = dir.join("gh");
    crate::test_paths::warm_stub(&gh, &r#"#!/bin/sh
if [ "$1" = repo ]; then echo '{"nameWithOwner":"org/repo"}'; exit 0; fi
echo "$4" >> 'DIR/calls.log'
if [ -f 'DIR/limit' ]; then echo 'gh: secondary rate limit' >&2; exit 1; fi
case "$4" in
  */check-runs) body='DIR/checks.json'; tag='"c1"'
    if [ -f 'DIR/pending' ]; then body='DIR/pending'; tag='"c2"'; fi ;;
  */actions/runs) body='DIR/runs.json'; tag='W/"r1"' ;;
  *) exit 97 ;;
esac
case "$*" in *"If-None-Match: $tag"*) printf 'HTTP/2.0 304 Not Modified
Etag: %s

' "$tag"; echo 'gh: HTTP 304' >&2; exit 1 ;; esac
printf 'HTTP/2.0 200 OK
Etag: %s

' "$tag"; cat "$body"
"#.replace("DIR", &dir.display().to_string()));
    let calls = || std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default();
    let daemon = || GhCiTransport {
        repo: "org/repo".to_string(), cwd: dir.clone(), gh_binary: gh.clone(),
        completed: Default::default(), recent: Default::default(),
    };
    let subscriber = CiCompleted { sha: sha.clone(), workflow: None };
    let wake = || ci_outcome(&ci_completed_runs(&daemon(), &subscriber).unwrap().expect("CI completed"));
    assert_eq!([wake(), wake()], ["success"; 2]);
    let check_runs = format!("repos/org/repo/commits/{sha}/check-runs");
    assert_eq!(calls().lines().collect::<Vec<_>>(), vec!["repos/org/repo/actions/runs", check_runs.as_str()], "one fetch each");

    // Both answers expire; nothing changed, so GitHub answers 304 to each.
    age_gh_cache(env.home(), 40 * 60);
    assert_eq!(wake(), "success", "a 304 serves the stored answer");
    assert_eq!(calls().lines().count(), 4);
    let usage = crate::gh_budget::usage(Duration::from_secs(3600), 10);
    assert_eq!((usage.total, usage.not_modified), (2, 2), "the 304s cost no quota");

    env.set("GH_HOST", "enterprise.example");
    std::fs::write(dir.join("pending"), serde_json::json!({"check_runs": [{"id": 1, "name": "CI",
        "status": "in_progress", "conclusion": null, "check_suite": {"id": 7}}]}).to_string()).unwrap();
    let checks = daemon().check_runs_for_sha(&sha).unwrap().unwrap();
    assert_eq!(checks[0]["status"], "in_progress");
    assert_eq!(calls().lines().count(), 5, "the mirrored SHA on another host needs its own read");
    env.set("GH_HOST", "github.com");
    env.set("GH_TOKEN", "second-fixture-account");
    env.set(crate::github_repo::GH_BIN_ENV, &gh);
    git(&dir, &["init", "-q"]);
    git(&dir, &["remote", "add", "origin", "https://github.com/org/repo.git"]);
    let root = crate::store::init_cas_dir(&dir).unwrap();
    let reminders = crate::store::open_reminder_store(&root).unwrap();
    let prompts = crate::store::open_prompt_queue_store(&root).unwrap();
    let agents: std::collections::HashMap<String, String> = std::collections::HashMap::from([("sup".into(), "supervisor".into()), ("peer".into(), "other".into())]);
    for target in agents.keys() {
        reminders.create_with_scope("sup", Some(target), "CI done", cas_store::ReminderTriggerType::Event,
            None, Some("ci_completed"), Some(&serde_json::json!({"sha": sha})), 0, Some("fixture"), None, true, None).unwrap();
    }
    let poll = || read_github(&root, &dir, "fixture", &BTreeSet::new(), &BTreeSet::new(),
        &BTreeSet::new(), &BTreeSet::new(), &Default::default());
    std::fs::write(dir.join("limit"), "").unwrap();
    for now in [1000, 1030, 1060, 1119] {
        env.set("CAS_TEST_GH_BUDGET_NOW", now.to_string());
        assert!(poll().is_err());
    }
    assert_eq!(calls().lines().count(), 6, "one attempt across both subscribers and the full hold");
    assert_eq!(crate::gh_budget::usage(Duration::from_secs(3600), 10).refused, 0, "no resubmissions during backoff");
    std::fs::remove_file(dir.join("limit")).unwrap();
    env.set("CAS_TEST_GH_BUDGET_NOW", "1120");
    let (wakes, pending) = poll().unwrap().ci_wakes;
    assert!(pending && wakes.is_empty());
    assert_eq!(calls().lines().count(), 8, "one list and one check at reset");

    std::fs::remove_file(dir.join("pending")).unwrap();
    env.set("CAS_TEST_GH_BUDGET_NOW", "1150");
    age_gh_cache(env.home(), 30);
    let (wakes, pending) = poll().unwrap().ci_wakes;
    assert!(!pending);
    assert_eq!(wakes.len(), 2);
    for wake in wakes.iter().chain(&wakes) {
        queue_and_events::fire_reminder(&wake.reminder, &reminders, &None, &Some(prompts.clone()),
            "fixture", "supervisor", &agents, Some(&ReminderTriggerContext::ci(wake)), &root);
    }
    assert_eq!(prompts.peek_all(10).unwrap().len(), 2);
    assert_eq!(calls().lines().count(), 10, "one unchanged list and one changed check at the next tick");
    let mut task = cas_types::Task::new("cas-published".into(), "Published lane".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.assignee = Some("worker".into());
    task.deliverables.work_target = Some(cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() });
    task.deliverables.factory_branch_anchor = Some(sha);
    task.deliverables.green_merge_commit = Some("f".repeat(40));
    crate::store::open_task_store_local(&root).unwrap().add(&task).unwrap();
    for _ in 0..3 {
        age_gh_cache(env.home(), 40 * 60);
        assert!(poll().unwrap().ci_wakes.0.is_empty());
    }
    assert_eq!(calls().lines().count(), 10, "no idle reads while awaiting batch closure");
    read_github(&root, &dir, "fixture", &BTreeSet::from(["main".into()]), &BTreeSet::new(),
        &BTreeSet::new(), &BTreeSet::new(), &Default::default()).unwrap();
    assert_eq!(calls().lines().skip(10).collect::<Vec<_>>(), ["repos/org/repo/actions/runs"]);
}

// app-test #[test]
pub fn a_held_exit_confirms_against_github_not_the_shared_snapshot_cas_c24e() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    let temp = tempfile::TempDir::new().unwrap();
    let (gh, listing) = (temp.path().join("gh"), temp.path().join("listing.json"));
    crate::test_paths::warm_stub(
        &gh,
        &format!(
            "#!/bin/sh\ncase \"$2\" in graphql) cat '{}' ;; *) printf '%s' '{{\"workflow_runs\":[]}}' ;; esac\n",
            listing.display()
        ),
    );
    let open = |nodes: &str| {
        std::fs::write(&listing, format!(r#"{{"data":{{"repository":{{"pullRequests":{{"nodes":[{nodes}]}}}}}}}}"#)).unwrap()
    };
    let daemon = || GhCiTransport {
        repo: "org/repo".to_string(),
        cwd: temp.path().to_path_buf(),
        gh_binary: gh.clone(),
        completed: Default::default(),
        recent: Default::default(),
    };
    let delivery = AwaitingMergeDelivery {
        task_id: "cas-held".to_string(),
        worker: "w".to_string(),
        branch: "factory/w".to_string(),
        branch_tip: None,
        pr_number: Some(5),
    };
    // GitHub is merging PR 5: it looks dequeued for one poll, so it is held.
    open(r#"{"number":5,"headRefName":"factory/w","headRefOid":"tip","isInMergeQueue":false,"updatedAt":"2026-11-06T01:00:00Z"}"#);
    let empty = BTreeSet::new();
    let held = collect_tracked_merge_queue_ejections(
        &daemon(), std::slice::from_ref(&delivery), &[], &BTreeSet::from([5]), &empty, &empty,
    )
    .unwrap();
    assert_eq!(held.held_exits, BTreeSet::from([5]));
    // It merged within the shared listing's lifetime: no longer open.
    open("");
    let confirmed = collect_tracked_merge_queue_ejections(
        &daemon(), std::slice::from_ref(&delivery), &[], &held.queued_prs, &empty, &held.held_exits,
    )
    .unwrap();
    assert!(confirmed.ejections.is_empty(), "a merged PR is never ejected: {:?}", confirmed.ejections);
}

// app-test #[test]
pub fn delivery_pr_observation_ignores_stale_head_from_a_reused_branch() {
    let delivery = AwaitingMergeDelivery {
        task_id: "cas-7ea6".to_string(),
        worker: "calm-octopus-51".to_string(),
        branch: "factory/calm-octopus-51".to_string(),
        branch_tip: Some("current-tip".to_string()),
        pr_number: None,
    };
    let transport = FakeTransport {
        runs: Vec::new(),
        pulls: Vec::new(),
        delivery_pulls: vec![delivery_pull(
            931,
            &delivery.branch,
            "old-tip",
            Some("2026-09-21T11:00:00Z"),
            Some("old-merge"),
        )],
        job: String::new(),
        log: None,
        calls: Cell::new(0),
    };
    assert!(
        collect_delivery_pr_observations(&transport, std::slice::from_ref(&delivery))
            .unwrap()
            .is_empty()
    );
}

// app-test #[test]
pub fn failed_completed_live_lane_emits_a_relay_with_job_and_test() {
    let transport = FakeTransport {
        runs: vec![run("factory/bright-otter", Some("failure"))],
        pulls: Vec::new(),
        delivery_pulls: Vec::new(),
        job: "Fast Validation".to_string(),
        log: Some("test contract_conflict_regression ... FAILED".to_string()),
        calls: Cell::new(0),
    };
    let watched = BTreeSet::from(["main".to_string(), "factory/bright-otter".to_string()]);
    let failures = collect_failures(&transport, &watched).unwrap();
    assert_eq!(failures.len(), 1);
    let body = relay_body(&failures[0]);
    assert!(body.contains("branch=\"factory/bright-otter\""));
    assert!(body.contains("Failing job: Fast Validation"));
    assert!(body.contains("First failing test: contract_conflict_regression"));
    assert!(crate::prompt_revalidation::parse_ci_red_run_envelope(&body));
    assert_eq!(transport.calls.get(), 1);
}

/// cas-c188: a transport that knows the branch tip and the run's failed
/// job (or that the run only had cancelled jobs).
struct TipTransport {
    runs: Vec<CiRun>,
    tip: Option<&'static str>,
    failed_job: Option<&'static str>,
    job_lookups: Cell<u8>,
}

impl CiTransport for TipTransport {
    fn completed_runs(&self) -> Result<Vec<CiRun>, CiWatchError> {
        Ok(self.runs.clone())
    }
    fn failing_job(&self, _: u64) -> Result<Option<String>, CiWatchError> {
        self.job_lookups.set(self.job_lookups.get() + 1);
        Ok(self.failed_job.map(str::to_string))
    }
    fn branch_tip(&self, _: &str) -> Result<Option<String>, CiWatchError> {
        Ok(self.tip.map(str::to_string))
    }
    fn failed_log(&self, _: u64) -> Result<Option<String>, CiWatchError> {
        Ok(None)
    }
    fn merge_queue_pull_requests(&self) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> {
        Ok(Vec::new())
    }
    fn delivery_pull_requests(
        &self,
        _: &str,
    ) -> Result<Vec<DeliveryPullRequest>, CiWatchError> {
        Ok(Vec::new())
    }
}

// app-test #[test]
pub fn cas_233e_watchdog_failure_is_not_main_ci_and_enqueues_no_relay() {
    let mut watchdog = run("main", Some("failure"));
    watchdog.name = "Stale queued-run watchdog".to_string();
    watchdog.event = "schedule".to_string();
    let transport = TipTransport {
        runs: vec![watchdog], tip: Some("deadbeef"),
        failed_job: Some("Cancel stale non-merge-group queued runs"), job_lookups: Cell::new(0),
    };
    let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()])).unwrap();
    let temp = tempfile::TempDir::new().unwrap();
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    for failure in &failures { emit_failure(&queue, "factory-session", failure).unwrap(); }
    assert!(queue.peek_all(10).unwrap().is_empty(), "housekeeping must never claim CI failed on main");
    assert_eq!(transport.job_lookups.get(), 0);
}

// app-test #[test]
pub fn cas_233e_housekeeping_cannot_hide_ci_failure_or_pollute_suppressed_history() {
    let mut old_watchdog = run_with("main", "deadbeef", 40, Some("failure"));
    old_watchdog.name = "Stale queued-run watchdog".to_string();
    old_watchdog.event = "schedule".to_string();
    let mut green_watchdog = old_watchdog.clone();
    green_watchdog.id = 42;
    green_watchdog.conclusion = Some("success".to_string());
    let transport = TipTransport {
        runs: vec![old_watchdog, run_with("main", "deadbeef", 41, Some("failure")), green_watchdog],
        tip: Some("deadbeef"), failed_job: Some("Fast Validation"), job_lookups: Cell::new(0),
    };
    let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()])).unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].run_id, 41);
    assert!(failures[0].suppressed_red_runs.is_empty());
    assert_eq!(transport.job_lookups.get(), 1);
}

// app-test #[test]
pub fn cas_233e_only_ci_push_and_merge_group_define_branch_verdict() {
    for (name, event, eligible) in [
        ("CI", "push", true), ("CI", "merge_group", true),
        ("CI", "schedule", false), ("CI", "workflow_dispatch", false),
        ("CI", "pull_request", false), ("Stale queued-run watchdog", "push", false),
        ("Other workflow", "merge_group", false),
    ] {
        let mut ci = run("main", Some("failure"));
        ci.name = name.to_string();
        ci.event = event.to_string();
        let transport = TipTransport {
            runs: vec![ci], tip: Some("deadbeef"),
            failed_job: Some("Fast Validation"), job_lookups: Cell::new(0),
        };
        let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()])).unwrap();
        assert_eq!(!failures.is_empty(), eligible, "{name}/{event}");
    }
}

/// cas-c188: main's latest completed run was seven weeks old, for commit
/// 5cf566c4, while main stood at fb1fb4da. A red run for a commit that is
/// not the branch tip is history and must not wake the supervisor.
// app-test #[test]
pub fn a_red_run_for_a_commit_that_is_not_the_branch_tip_is_silent_cas_c188() {
    let transport = TipTransport {
        runs: vec![run_with(
            "main",
            "5cf566c4",
            31_120_167_290,
            Some("failure"),
        )],
        tip: Some("fb1fb4da"),
        failed_job: Some("Fast Validation"),
        job_lookups: Cell::new(0),
    };
    let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()]))
        .expect("the run list is valid");
    assert!(failures.is_empty());
    assert_eq!(
        transport.job_lookups.get(),
        0,
        "no job lookup for a stale run"
    );
}

/// cas-c188: a run whose jobs were cancelled (and the rest passed) failed
/// nothing; it is not a red run and there is no failing job to name.
// app-test #[test]
pub fn a_run_with_only_cancelled_jobs_is_not_red_cas_c188() {
    let transport = TipTransport {
        runs: vec![run_with("main", "fb1fb4da", 43, Some("failure"))],
        tip: Some("fb1fb4da"),
        failed_job: None,
        job_lookups: Cell::new(0),
    };
    let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()]))
        .expect("the run list is valid");
    assert!(failures.is_empty());
    assert!(job_conclusion_is_failure(Some("failure")));
    assert!(job_conclusion_is_failure(Some("timed_out")));
    assert!(!job_conclusion_is_failure(Some("cancelled")));
    assert!(!job_conclusion_is_failure(Some("skipped")));
    assert!(!job_conclusion_is_failure(None));
}

/// cas-c188: a red run at the branch tip with a failed job still wakes the
/// supervisor, naming that job.
// app-test #[test]
pub fn a_red_run_at_the_tip_names_its_failed_job_cas_c188() {
    let transport = TipTransport {
        runs: vec![run_with("main", "fb1fb4da", 44, Some("failure"))],
        tip: Some("fb1fb4da"),
        failed_job: Some("Fast Validation"),
        job_lookups: Cell::new(0),
    };
    let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()]))
        .expect("the run list is valid");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].failing_job, "Fast Validation");
    assert!(relay_body(&failures[0]).contains("Failing job: Fast Validation"));
}

// app-test #[test]
pub fn red_run_followed_by_green_is_silent_without_failed_run_lookups() {
    let transport = FakeTransport {
        runs: vec![
            run_with("main", "stale-red", 41, Some("failure")),
            run_with("main", "current-green", 42, Some("success")),
        ],
        pulls: Vec::new(),
        delivery_pulls: Vec::new(),
        job: "should not run".to_string(),
        log: None,
        calls: Cell::new(0),
    };

    let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()]))
        .expect("the run list is valid");

    assert!(failures.is_empty());
    assert_eq!(transport.calls.get(), 0);
}

// app-test #[test]
pub fn newest_red_run_is_the_only_alert_and_names_suppressed_range() {
    let transport = FakeTransport {
        runs: vec![
            run_with("main", "oldest-red", 40, Some("failure")),
            run_with("main", "middle-red", 41, Some("failure")),
            run_with("main", "current-red", 42, Some("failure")),
        ],
        pulls: Vec::new(),
        delivery_pulls: Vec::new(),
        job: "Fast Validation".to_string(),
        log: None,
        calls: Cell::new(0),
    };

    let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()]))
        .expect("the run list is valid");

    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].head_sha, "current-red");
    assert_eq!(transport.calls.get(), 1);
    let body = relay_body(&failures[0]);
    assert!(body.contains("Suppressed 2 historical red run(s)"));
    assert!(body.contains("oldest-red through middle-red"));
}

// app-test #[test]
pub fn repeat_failure_has_one_stable_branch_sha_dedupe_key() {
    let failure = CiFailure {
        branch: "main".to_string(),
        head_sha: "abc123".to_string(),
        run_id: 1,
        delivery: None,
        run_url: "url".to_string(),
        failing_job: "test".to_string(),
        failing_test: None,
        suppressed_red_runs: Vec::new(),
        merged_into: None,
    };
    assert_eq!(failure.dedupe_key(), "ci-red-run:main:abc123");
    assert_eq!(failure.dedupe_key(), failure.clone().dedupe_key());
}


/// cas-6c13: a red run on a lane already merged into an integration
/// branch is a critical blocker wake that names that branch.
// app-test #[test]
pub fn red_run_on_a_merged_lane_is_a_blocker_naming_the_integration_branch() {
    let temp = tempfile::TempDir::new().unwrap();
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    let failure = CiFailure {
        branch: "factory/noble-gopher-88-cas-38e7".to_string(),
        head_sha: "bc452ab0d".to_string(),
        run_id: 38684348776,
        delivery: None,
        run_url: "https://github.test/runs/38684348776".to_string(),
        failing_job: "Scoped Validation".to_string(),
        failing_test: None,
        suppressed_red_runs: Vec::new(),
        merged_into: Some("release-flow/c-runtime-removal".to_string()),
    };
    assert!(emit_failure(&queue, "factory-session", &failure).unwrap());
    let rows = queue.peek_all(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].priority, NotificationPriority::Critical);
    assert_eq!(
        rows[0].summary.as_deref(),
        Some(
            "BLOCKER: merged lane factory/noble-gopher-88-cas-38e7 is red in release-flow/c-runtime-removal"
        )
    );
    assert!(rows[0].prompt.contains(
        "BLOCKER: this commit is already merged into release-flow/c-runtime-removal"
    ));
    assert!(crate::prompt_revalidation::parse_ci_red_run_envelope(
        &rows[0].prompt
    ));
}

// app-test #[test]
pub fn mark_merged_failures_names_the_branch_that_contains_the_red_commit() {
    let temp = tempfile::TempDir::new().unwrap();
    let repo = temp.path();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(repo)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&["checkout", "-q", "-b", "factory/merged"]);
    git(&["commit", "-q", "--allow-empty", "-m", "merged lane"]);
    let merged = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-q", "-b", "factory/open", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "open lane"]);
    let open = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-q", "-b", "epic/release", "main"]);
    git(&[
        "merge",
        "-q",
        "--no-ff",
        "-m",
        "merge lane",
        "factory/merged",
    ]);
    let failure = |branch: &str, sha: &str| CiFailure {
        branch: branch.to_string(),
        head_sha: sha.to_string(),
        run_id: 1,
        delivery: None,
        run_url: "url".to_string(),
        failing_job: "Scoped Validation".to_string(),
        failing_test: None,
        suppressed_red_runs: Vec::new(),
        merged_into: None,
    };
    let marked = mark_merged_failures(
        repo,
        vec![
            failure("factory/merged", &merged),
            failure("factory/open", &open),
        ],
    );
    assert_eq!(marked[0].merged_into.as_deref(), Some("epic/release"));
    assert_eq!(
        marked[1].merged_into, None,
        "an unmerged lane stays a routine notice"
    );
}

// app-test #[test]
pub fn red_run_receipt_survives_delivery_cleanup_and_reopened_watch_cycle() {
    let temp = tempfile::TempDir::new().unwrap();
    let queue = SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    let failure = CiFailure {
        branch: "main".to_string(),
        head_sha: "abc123".to_string(),
        run_id: 1,
        delivery: None,
        run_url: "https://github.test/runs/1".to_string(),
        failing_job: "Fast Validation".to_string(),
        failing_test: None,
        suppressed_red_runs: Vec::new(),
        merged_into: None,
    };

    assert!(emit_failure(&queue, "factory-session", &failure).unwrap());
    assert_eq!(queue.poll_for_target("supervisor", 10).unwrap().len(), 1);
    assert_eq!(queue.cleanup_old(0).unwrap(), 0);
    drop(queue);

    let reopened = SqlitePromptQueueStore::open(temp.path()).unwrap();
    reopened.init().unwrap();
    assert!(!emit_failure(&reopened, "factory-session", &failure).unwrap());
}

// app-test #[test]
pub fn green_runs_are_silent_without_expensive_job_lookup() {
    let transport = FakeTransport {
        runs: vec![run("main", Some("success"))],
        pulls: Vec::new(),
        delivery_pulls: Vec::new(),
        job: "should not run".to_string(),
        log: None,
        calls: Cell::new(0),
    };
    let failures = collect_failures(&transport, &BTreeSet::from(["main".to_string()])).unwrap();
    assert!(failures.is_empty());
    assert_eq!(transport.calls.get(), 0);
}

// app-test #[test]
pub fn failed_merge_group_ejection_is_once_per_episode_and_rearms_on_requeue() {
    let delivery = AwaitingMergeDelivery {
        task_id: "cas-fc35".to_string(),
        worker: "fast-jaguar-59".to_string(),
        branch: "factory/fast-jaguar-59".to_string(),
        branch_tip: None,
        pr_number: None,
    };
    let mut failed = run_with(
        "gh-readonly-queue/main/pr-556-base",
        "queue-sha",
        901,
        Some("failure"),
    );
    failed.event = "merge_group".to_string();
    let mut ahead = run_with("gh-readonly-queue/main/pr-555-trunk", "base", 900, Some("failure"));
    ahead.event = "merge_group".to_string();
    let ejected = FakeTransport {
        runs: vec![failed.clone(), ahead],
        pulls: vec![pull(556, &delivery.branch, false, "2026-08-20T15:32:03Z")],
        delivery_pulls: Vec::new(),
        job: String::new(),
        log: None,
        calls: Cell::new(0),
    };
    let first = collect_merge_queue_ejections(
        &ejected,
        std::slice::from_ref(&delivery),
        &BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(first.ejections.len(), 1);
    assert_eq!(first.ejections[0].failed_run_id, Some(901));
    // cas-25ce: a failed group entry ahead (the run whose head is this
    // entry's `pr-556-<base>`) is named as the possible cause.
    assert_eq!(first.ejections[0].ahead, AheadEntry::Failed(900));
    // cas-f2ea: an entry ahead still running holds the exit for one
    // confirming poll, then reports Unknown (never this PR's own failure).
    let mut running = run_with("gh-readonly-queue/main/pr-555-trunk", "base", 900, None);
    (running.event, running.status) = ("merge_group".to_string(), "in_progress".to_string());
    let pending = FakeTransport {
        runs: vec![failed.clone(), running], pulls: ejected.pulls.clone(), delivery_pulls: Vec::new(),
        job: String::new(), log: None, calls: Cell::new(0),
    };
    let held = collect_tracked_merge_queue_ejections(&pending, std::slice::from_ref(&delivery), &[],
        &BTreeSet::new(), &BTreeSet::new(), &BTreeSet::new()).unwrap();
    assert!(held.ejections.is_empty() && held.held_exits.contains(&556));
    let confirmed = collect_tracked_merge_queue_ejections(&pending, std::slice::from_ref(&delivery), &[],
        &BTreeSet::new(), &BTreeSet::new(), &held.held_exits).unwrap();
    assert_eq!(confirmed.ejections[0].ahead, AheadEntry::Unknown);
    assert_eq!(first.ejections[0].occurrence, "queue-exit:2026-08-20T15:32:03Z");

    let observed_exit = collect_merge_queue_ejections(
        &ejected, std::slice::from_ref(&delivery), &BTreeSet::from([556]),
    ).unwrap();
    assert_eq!(observed_exit.ejections[0].occurrence, first.ejections[0].occurrence,
        "dropping in-memory queue membership or restarting cannot create another occurrence");

    // A real requeue/dequeue with only the historical failed run still rearms.
    let mut stale_run_exit = FakeTransport {
        runs: vec![failed.clone()], pulls: ejected.pulls.clone(), delivery_pulls: Vec::new(),
        job: String::new(), log: None, calls: Cell::new(0),
    };
    stale_run_exit.pulls[0].updated_at = "2026-08-20T15:41:00Z".into();
    let stale = collect_merge_queue_ejections(
        &stale_run_exit, std::slice::from_ref(&delivery), &BTreeSet::from([556]),
    ).unwrap();
    let stale_replay = collect_merge_queue_ejections(
        &stale_run_exit, std::slice::from_ref(&delivery), &BTreeSet::new(),
    ).unwrap();
    assert_ne!(stale.ejections[0].occurrence, first.ejections[0].occurrence,
        "a later queue exit must not be suppressed by an old failed run");
    assert_eq!(stale.ejections[0].occurrence, stale_replay.ejections[0].occurrence);

    let requeued = FakeTransport {
        runs: vec![failed],
        pulls: vec![pull(556, &delivery.branch, true, "2026-08-20T15:40:00Z")],
        delivery_pulls: Vec::new(),
        job: String::new(),
        log: None,
        calls: Cell::new(0),
    };
    let queued = collect_merge_queue_ejections(
        &requeued,
        std::slice::from_ref(&delivery),
        &BTreeSet::new(),
    )
    .unwrap();
    assert!(queued.ejections.is_empty(), "normal requeue must be silent");
    assert_eq!(queued.queued_prs, BTreeSet::from([556]));

    let mut second_failed = run_with(
        "gh-readonly-queue/main/pr-556-next-base",
        "queue-sha-2",
        902,
        Some("failure"),
    );
    second_failed.event = "merge_group".to_string();
    let re_ejected = FakeTransport {
        runs: vec![second_failed],
        pulls: vec![pull(556, &delivery.branch, false, "2026-08-20T15:42:00Z")],
        delivery_pulls: Vec::new(),
        job: String::new(),
        log: None,
        calls: Cell::new(0),
    };
    let second =
        collect_merge_queue_ejections(&re_ejected, &[delivery], &queued.queued_prs).unwrap();
    assert_eq!(second.ejections.len(), 1);
    assert_eq!(second.ejections[0].failed_run_id, Some(902));
    assert_ne!(
        first.ejections[0].occurrence,
        second.ejections[0].occurrence
    );

    let normal_merge = FakeTransport {
        runs: Vec::new(),
        pulls: Vec::new(),
        delivery_pulls: Vec::new(),
        job: String::new(),
        log: None,
        calls: Cell::new(0),
    };
    let normal_delivery = AwaitingMergeDelivery {
        task_id: "cas-fc35".to_string(),
        worker: "fast-jaguar-59".to_string(),
        branch: "factory/fast-jaguar-59".to_string(),
        branch_tip: None,
        pr_number: None,
    };
    assert!(
        collect_merge_queue_ejections(
            &normal_merge,
            &[normal_delivery],
            &BTreeSet::from([556]),
        )
        .unwrap()
        .ejections
        .is_empty(),
        "a normally merged PR must not relay"
    );
}

/// cas-73fa: one queue exit is one notice. A dequeue seen before its
/// failed run is listed waits one poll and then reports once, with the
/// run. A PR that merges between the two polls is never reported.
// app-test #[test]
pub fn a_queue_exit_without_a_failed_run_waits_one_confirming_poll_cas_73fa() {
    let delivery = AwaitingMergeDelivery {
        task_id: "cas-db9d".to_string(), worker: "happy-shark-29".to_string(),
        branch: "factory/happy-shark-29".to_string(), branch_tip: None, pr_number: None,
    };
    let transport = |runs: Vec<CiRun>, pulls: Vec<MergeQueuePullRequest>| FakeTransport {
        runs, pulls, delivery_pulls: Vec::new(), job: String::new(), log: None, calls: Cell::new(0),
    };
    let poll = |t: &FakeTransport, queued: &BTreeSet<u64>, held: &BTreeSet<u64>| collect_tracked_merge_queue_ejections(
        t, std::slice::from_ref(&delivery), &[], queued, &BTreeSet::new(), held,
    ).unwrap();
    let dequeued = vec![pull(1479, &delivery.branch, false, "2026-11-04T20:12:50Z")];
    let first = poll(&transport(Vec::new(), dequeued.clone()), &BTreeSet::from([1479]), &BTreeSet::new());
    assert!(first.ejections.is_empty(), "a run-less exit waits for a confirming poll");
    assert_eq!(first.held_exits, BTreeSet::from([1479]));

    let merged = poll(&transport(Vec::new(), Vec::new()), &first.queued_prs, &first.held_exits);
    assert!(merged.ejections.is_empty(), "a PR that merged in between is not an ejection");

    let confirmed = poll(&transport(Vec::new(), dequeued.clone()), &first.queued_prs, &first.held_exits);
    assert_eq!(confirmed.ejections.len(), 1, "still dequeued on the confirming poll");
    let mut failed = run_with("gh-readonly-queue/main/pr-1479-base", "queue-sha", 41904635260, Some("failure"));
    failed.event = "merge_group".to_string();
    let later = poll(&transport(vec![failed.clone()], dequeued.clone()), &confirmed.queued_prs, &confirmed.held_exits);
    assert!(later.ejections.iter().all(|e| e.occurrence == confirmed.ejections[0].occurrence),
        "a failed run listed after the exit is the same episode, not a second notice: {:?}", later.ejections);

    // cas-e722: a fail-fast run ejects its entry while still cancelling.
    // The exit waits for that run past the confirming poll, then is
    // judged by it (it ends `cancelled`), not by the older failed run.
    let mut cancelling = run_with("gh-readonly-queue/main/pr-1479-next", "queue-sha-2", 41904635270, None);
    (cancelling.event, cancelling.status) = ("merge_group".to_string(), "in_progress".to_string());
    cancelling.created_at = Some(chrono::Utc::now());
    let held = BTreeSet::from([1479]);
    let waiting = poll(&transport(vec![failed.clone(), cancelling.clone()], dequeued.clone()), &held, &held);
    assert!(waiting.ejections.is_empty() && waiting.held_exits.contains(&1479));
    let mut stuck = cancelling.clone();
    stuck.created_at = Some(chrono::Utc::now() - chrono::Duration::hours(2));
    assert_eq!(poll(&transport(vec![failed.clone(), stuck], dequeued.clone()), &held, &held).ejections.len(), 1,
        "a run stuck for over an hour holds nothing");
    (cancelling.status, cancelling.conclusion) = ("completed".to_string(), Some("cancelled".to_string()));
    let judged = poll(&transport(vec![failed, cancelling], dequeued), &waiting.queued_prs, &waiting.held_exits);
    assert_eq!(judged.ejections[0].failed_run_id, Some(41904635270));
}

// app-test #[test]
pub fn failed_required_pr_lane_run_matches_current_head_and_delivery() {
    let delivery = AwaitingMergeDelivery {
        task_id: "cas-pr-lane".to_string(),
        worker: "bright-otter".to_string(),
        branch: "factory/bright-otter".to_string(),
        branch_tip: None,
        pr_number: None,
    };
    let transport = FakeTransport {
        runs: vec![run_with(
            "factory/bright-otter",
            "current-head",
            903,
            Some("failure"),
        )],
        pulls: vec![armed_pull(
            659,
            &delivery.branch,
            "current-head",
            true,
            "2026-08-31T20:31:00Z",
        )],
        delivery_pulls: Vec::new(),
        job: REQUIRED_PR_LANE_CHECK.to_string(),
        log: None,
        calls: Cell::new(0),
    };
    let poll = collect_merge_queue_ejections_with_arm_state(
        &transport,
        std::slice::from_ref(&delivery),
        &BTreeSet::new(),
        &BTreeSet::new(),
    )
    .unwrap();

    assert_eq!(poll.queued_prs, BTreeSet::from([659]));
    assert_eq!(poll.pr_lane_failures.len(), 1);
    let failure = &poll.pr_lane_failures[0];
    assert_eq!(failure.task_id, "cas-pr-lane");
    assert_eq!(failure.worker, "bright-otter");
    assert_eq!(failure.pr_number, 659);
    assert_eq!(failure.head_sha, "current-head");
    assert_eq!(failure.run_id, 903);
    assert_eq!(failure.check_name, REQUIRED_PR_LANE_CHECK);
}

// app-test #[test]
pub fn stale_head_and_other_checks_do_not_create_pr_lane_failure() {
    let delivery = AwaitingMergeDelivery {
        task_id: "cas-pr-lane".to_string(),
        worker: "bright-otter".to_string(),
        branch: "factory/bright-otter".to_string(),
        branch_tip: None,
        pr_number: None,
    };
    let transport = FakeTransport {
        runs: vec![
            run_with(
                &delivery.branch,
                "old-head",
                904,
                Some("failure"),
            ),
            run_with(
                &delivery.branch,
                "current-head",
                905,
                Some("failure"),
            ),
        ],
        pulls: vec![armed_pull(
            659,
            &delivery.branch,
            "current-head",
            true,
            "2026-08-31T20:31:00Z",
        )],
        delivery_pulls: Vec::new(),
        job: "macOS Check".to_string(),
        log: None,
        calls: Cell::new(0),
    };
    let failures = collect_pr_lane_failures(
        &transport,
        std::slice::from_ref(&delivery),
        &transport.pulls,
        &transport.runs,
    )
    .unwrap();
    assert!(failures.is_empty());
    assert_eq!(transport.calls.get(), 1);
}

// app-test #[test]
pub fn auto_merge_arm_loss_after_green_checks_is_one_episode() {
    let delivery = AwaitingMergeDelivery {
        task_id: "cas-pr-arm".to_string(),
        worker: "bright-otter".to_string(),
        branch: "factory/bright-otter".to_string(),
        branch_tip: None,
        pr_number: None,
    };
    let armed = FakeTransport {
        runs: Vec::new(),
        pulls: vec![armed_pull(
            660,
            &delivery.branch,
            "current-head",
            false,
            "2026-08-31T20:00:00Z",
        )],
        delivery_pulls: Vec::new(),
        job: String::new(),
        log: None,
        calls: Cell::new(0),
    };
    let first = collect_merge_queue_ejections_with_arm_state(
        &armed,
        std::slice::from_ref(&delivery),
        &BTreeSet::new(),
        &BTreeSet::new(),
    )
    .unwrap();
    assert!(first.ejections.is_empty());
    assert_eq!(first.auto_merge_prs, BTreeSet::from([660]));

    let mut disarmed_pull = armed.pulls[0].clone();
    disarmed_pull.is_in_merge_queue = false;
    disarmed_pull.updated_at = "2026-08-31T20:04:00Z".to_string();
    disarmed_pull.auto_merge_request = None;
    let disarmed = FakeTransport {
        runs: Vec::new(),
        pulls: vec![disarmed_pull],
        delivery_pulls: Vec::new(),
        job: String::new(),
        log: None,
        calls: Cell::new(0),
    };
    let second = collect_merge_queue_ejections_with_arm_state(
        &disarmed,
        std::slice::from_ref(&delivery),
        &first.queued_prs,
        &first.auto_merge_prs,
    )
    .unwrap();
    assert_eq!(second.ejections.len(), 1);
    assert_eq!(second.ejections[0].failed_run_id, None);
    assert_eq!(
        second.ejections[0].occurrence,
        "auto-merge-disarmed:current-head:2026-08-31T20:04:00Z"
    );

    let replay = collect_merge_queue_ejections_with_arm_state(
        &disarmed,
        std::slice::from_ref(&delivery),
        &second.queued_prs,
        &second.auto_merge_prs,
    )
    .unwrap();
    assert!(replay.ejections.is_empty());
}

// app-test #[test]
pub fn pr_lane_failure_dedupe_is_pr_head_scoped() {
    let failure = PrLaneFailure {
        branch: "factory/bright-otter".into(), delivery: None,
        task_id: "cas-pr-lane".to_string(),
        worker: "bright-otter".to_string(),
        pr_number: 659,
        head_sha: "head-a".to_string(),
        run_id: 1,
        run_url: "url".to_string(),
        check_name: REQUIRED_PR_LANE_CHECK.to_string(),
    };
    assert_eq!(failure.dedupe_key(), "pr-lane-failed:659:head-a");
    let rerun = PrLaneFailure { run_id: 2, ..failure.clone() };
    assert_eq!(failure.dedupe_key(), rerun.dedupe_key());
    let corrective = PrLaneFailure {
        head_sha: "head-b".to_string(),
        ..failure
    };
    assert_ne!(rerun.dedupe_key(), corrective.dedupe_key());
}

// app-test #[test]
pub fn unavailable_auth_or_transport_is_a_nonfatal_result() {
    struct NoAuth;
    impl CiTransport for NoAuth {
        fn completed_runs(&self) -> Result<Vec<CiRun>, CiWatchError> {
            Err(CiWatchError::Unavailable(
                "gh auth login required".to_string(),
            ))
        }
        fn failing_job(&self, _: u64) -> Result<Option<String>, CiWatchError> {
            unreachable!()
        }
        fn failed_log(&self, _: u64) -> Result<Option<String>, CiWatchError> {
            unreachable!()
        }
        fn merge_queue_pull_requests(
            &self,
        ) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> {
            unreachable!()
        }
        fn delivery_pull_requests(
            &self,
            _: &str,
        ) -> Result<Vec<DeliveryPullRequest>, CiWatchError> {
            unreachable!()
        }
    }
    assert!(matches!(
        collect_failures(&NoAuth, &BTreeSet::new()),
        Err(CiWatchError::Unavailable(_))
    ));
}

// app-test #[test]
pub fn external_wake_filters_have_durable_branch_and_tag_shapes() {
    let branch = parse_external_wake_condition(
        EXTERNAL_BRANCH_CONTAINED_EVENT,
        &serde_json::json!({
            "commit": "abc123",
            "branch": "factory/worker",
            "target_branch": "main"
        }),
    )
    .unwrap();
    assert_eq!(
        branch,
        ExternalWakeCondition::BranchContained {
            commit: "abc123".to_string(),
            target_branch: "main".to_string(),
        }
    );

    let tag = parse_external_wake_condition(
        EXTERNAL_TAG_EXISTS_EVENT,
        &serde_json::json!({"tag": "v3.6.0"}),
    )
    .unwrap();
    assert_eq!(
        tag,
        ExternalWakeCondition::TagExists {
            tag: "v3.6.0".to_string()
        }
    );
}

/// GH #1208: `origin/staging` used to fetch `refs/heads/origin/staging`,
/// which never exists, so the reminder could never fire.
// app-test #[test]
pub fn external_target_branch_drops_remote_tracking_prefix() {
    for (raw, bare) in [
        ("staging", "staging"),
        ("origin/staging", "staging"),
        ("refs/remotes/origin/epic/v41", "epic/v41"),
        ("refs/heads/main", "main"),
        (" origin/main ", "main"),
        ("origin/", ""),
    ] {
        assert_eq!(normalize_external_target_branch(raw), bare, "{raw:?}");
    }
    let legacy = parse_external_wake_condition(
        EXTERNAL_BRANCH_CONTAINED_EVENT,
        &serde_json::json!({"branch": "factory/x", "target": "origin/staging"}),
    )
    .unwrap();
    assert_eq!(
        legacy,
        ExternalWakeCondition::BranchContained {
            commit: "factory/x".to_string(),
            target_branch: "staging".to_string(),
        }
    );
    assert!(parse_external_wake_condition(
        EXTERNAL_BRANCH_CONTAINED_EVENT,
        &serde_json::json!({"commit": "abc", "target_branch": "origin/"}),
    )
    .is_err());
}

// app-test #[test]
pub fn external_wake_git_probe_uses_fresh_origin_and_reports_observation() {
    let temp = tempfile::TempDir::new().unwrap();
    git(temp.path(), &["init", "--bare", "-q", "origin.git"]);
    let origin = temp.path().join("origin.git");
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test"]);
    std::fs::write(repo.join("file"), "first\n").unwrap();
    git(&repo, &["add", "file"]);
    git(&repo, &["commit", "-qm", "first"]);
    let first = git_output(&repo, &["rev-parse", "HEAD"]);
    // release.sh creates an annotated tag before the build and push.
    git(&repo, &["tag", "-a", "v1", "-m", "release v1"]);
    git(&repo, &["branch", "-M", "factory/crisp-crane-67"]);
    git(&repo, &["checkout", "--orphan", "main"]);
    git(&repo, &["rm", "-rf", "."]);
    std::fs::write(repo.join("unrelated"), "main\n").unwrap();
    git(&repo, &["add", "unrelated"]);
    git(&repo, &["commit", "-qm", "unrelated main"]);
    git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["checkout", "-q", "factory/crisp-crane-67"]);
    // Keep the local main ref pointed at the delivered commit while the
    // remote main remains unrelated. The pre-fix probe incorrectly fired
    // by resolving the unqualified target_branch against this local ref.
    git(&repo, &["branch", "-f", "main", first.as_str()]);
    // Also pin a stale remote-tracking ref and make the remote
    // unavailable: a failed refresh must not fall back to this stale
    // value.
    git(
        &repo,
        &["update-ref", "refs/remotes/origin/main", first.as_str()],
    );
    let missing_origin = temp.path().join("missing-origin.git");
    git(
        &repo,
        &["remote", "set-url", "origin", missing_origin.to_str().unwrap()],
    );

    let condition = ExternalWakeCondition::BranchContained {
        commit: first.clone(),
        target_branch: "main".to_string(),
    };
    let tag_condition = ExternalWakeCondition::TagExists {
        tag: "v1".to_string(),
    };
    assert!(external_wake_condition_observation(&repo, &tag_condition)
        .unwrap()
        .is_none());
    assert!(!external_wake_condition_satisfied(&repo, &condition).unwrap());
    assert!(external_wake_condition_observation(&repo, &condition)
        .unwrap()
        .is_none());

    // Move the remote target forward to contain the source commit. The
    // next fresh fetch flips the condition exactly once for the pending
    // reminder edge, and records the ref/SHA used for that decision.
    git(
        &repo,
        &["remote", "set-url", "origin", origin.to_str().unwrap()],
    );
    // The tag only becomes observable once it is published to origin.
    git(&repo, &["push", "-q", "origin", "refs/tags/v1"]);
    let tag_observation = external_wake_condition_observation(&repo, &tag_condition)
        .unwrap()
        .unwrap();
    assert_eq!(tag_observation.compared_ref, "refs/tags/v1");
    assert_eq!(
        tag_observation.compared_sha,
        git_output(&repo, &["rev-parse", "refs/tags/v1"])
    );
    assert!(tag_condition
        .description_with_observation(&tag_observation)
        .contains(&format!("refs/tags/v1@{}", tag_observation.compared_sha)));
    git(&repo, &["tag", "-d", "v1"]);
    assert!(external_wake_condition_satisfied(&repo, &tag_condition).unwrap());
    git(
        &repo,
        &[
            "push",
            "-q",
            "--force",
            "origin",
            "factory/crisp-crane-67:main",
        ],
    );
    let observation = external_wake_condition_observation(&repo, &condition)
        .unwrap()
        .unwrap();
    assert_eq!(observation.compared_ref, "refs/remotes/origin/main");
    assert_eq!(observation.compared_sha, first);
    assert!(external_wake_condition_satisfied(&repo, &condition).unwrap());

    assert!(external_wake_condition_satisfied(
        &repo,
        &ExternalWakeCondition::BranchContained {
            commit: observation.compared_sha.clone(),
            target_branch: "main".to_string(),
        }
    )
    .unwrap());
    // A failed remote probe must ignore even an existing local tag.
    git(&repo, &["tag", "-a", "v1", "-m", "local replacement"]);
    git(
        &repo,
        &["remote", "set-url", "origin", missing_origin.to_str().unwrap()],
    );
    assert!(external_wake_condition_observation(&repo, &tag_condition)
        .unwrap()
        .is_none());
    assert!(!external_wake_condition_satisfied(&repo, &tag_condition).unwrap());
    assert!(!external_wake_condition_satisfied(
        &repo,
        &ExternalWakeCondition::TagExists {
            tag: "not-created".to_string(),
        }
    )
    .unwrap());
}

fn git(repo: &std::path::Path, args: &[&str]) {
    assert!(
        crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .status()
            .unwrap()
            .success(),
        "git {:?} failed",
        args
    );
}

fn git_output(repo: &std::path::Path, args: &[&str]) -> String {
    let output = crate::bounded_process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {:?} failed", args);
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}
