//! cas-fd0a: the ejection wake names the failing job and tracks epic PRs; it
//! never re-enqueues.

use super::*;
use crate::factory::daemon::runtime::ci_watch::{
    CiRun, CiWatchError, DeliveryPullRequest, FailedJob, MergeQueuePullRequest,
};

/// A transport whose failed run has `job` (and optionally `step`), or whose
/// job lookup errors when `job` is `None`. `ahead` names run 2's job.
#[derive(Default)]
struct Fake<'log> {
    job: Option<&'static str>,
    step: Option<&'static str>,
    log: Option<&'log str>,
    ahead: Option<&'static str>,
    log_reads: std::cell::Cell<u32>,
    annotations: &'static [&'static str],
    flakes: &'static [&'static str],
}

fn failing_job(transport: &Fake<'_>, run_id: Option<u64>) -> Option<String> {
    FailedRunLookups::default().failing_job(transport, run_id)
}

impl CiTransport for Fake<'_> {
    fn completed_runs(&self) -> Result<Vec<CiRun>, CiWatchError> {
        Ok(Vec::new())
    }
    fn failing_job(&self, _: u64) -> Result<Option<String>, CiWatchError> {
        Ok(self.job.map(str::to_string))
    }
    fn failed_job_detail(&self, run_id: u64) -> Result<Option<FailedJob>, CiWatchError> {
        match if run_id == 2 { self.ahead } else { self.job } {
            Some(name) => Ok(Some(FailedJob {
                name: name.to_string(),
                step: self.step.map(str::to_string),
            })),
            None => Err(CiWatchError::Unavailable("gh is offline".to_string())),
        }
    }
    fn failed_log(&self, _: u64) -> Result<Option<String>, CiWatchError> {
        self.log_reads.set(self.log_reads.get() + 1);
        Ok(self.log.map(str::to_string))
    }
    fn failed_job_annotations(&self, _: u64) -> Result<Vec<String>, CiWatchError> {
        Ok(self.annotations.iter().map(|a| a.to_string()).collect())
    }
    fn known_flaky_tests(&self, _: u64, _: u64, tests: &[String]) -> Result<Vec<String>, CiWatchError> {
        Ok(tests.iter().filter(|test| self.flakes.contains(&test.as_str())).cloned().collect())
    }
    fn merge_queue_pull_requests(&self) -> Result<Vec<MergeQueuePullRequest>, CiWatchError> {
        Ok(Vec::new())
    }
    fn delivery_pull_requests(&self, _: &str) -> Result<Vec<DeliveryPullRequest>, CiWatchError> {
        Ok(Vec::new())
    }
}

// app-test #[test]
pub fn failing_job_names_the_job_and_its_failed_step() {
    let with_step = Fake {
        job: Some("Fast Validation — CI tiers"),
        step: Some("Test release publication guards"),
        log: None,
        ..Fake::default()
    };
    assert_eq!(
        failing_job(&with_step, Some(38647056637)).as_deref(),
        Some("Fast Validation — CI tiers › Test release publication guards")
    );
    // cas-25ce: the log's failing tests ride along, each once, for the
    // worker's one batched repair. cas-d5f6: the log is real `gh run view
    // --log-failed` output (run 44882742591), whose lines carry a
    // job/step/timestamp prefix and colour codes.
    const LOG: &str = include_str!("fixtures/gh-log-failed-44882742591.txt");
    let red = [
        "gates::registry_tests::every_registered_refusal_site_emits_its_code",
        "mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::retargeted_remote_only_epic_parks_unmerged_delivery_cas_1cc7",
    ];
    let with_tests = Fake {
        job: Some("Rust Suite"),
        step: Some("nextest"),
        log: Some(LOG),
        ..Fake::default()
    };
    // cas-f2ea: one watcher's lookups keep the named job across polls, so a
    // repeat ejection never downloads its failed log again.
    let lookups = FailedRunLookups::default();
    for _ in 0..3 {
        assert_eq!(
            lookups.failing_job(&with_tests, Some(1)).as_deref(),
            Some(format!("Rust Suite › nextest (failing tests: {})", red.join(", ")).as_str())
        );
    }
    assert_eq!(with_tests.log_reads.get(), 1);
    // These names feed the class-audit fact.
    assert_eq!(lookups.failing_test_names(Some(1)), red);
    // nextest's own status lines name the same tests without libtest output.
    let nextest: String = LOG.lines().filter(|line| line.contains("FAIL^[[0m [")).map(|line| format!("{line}\n")).collect();
    assert_eq!(crate::factory::daemon::runtime::ci_watch::failing_tests(&nextest).collect::<Vec<_>>(), red);
    let job_only = Fake {
        job: Some("macOS Check"),
        step: None,
        log: None,
        ..Fake::default()
    };
    assert_eq!(
        failing_job(&job_only, Some(1)).as_deref(),
        Some("macOS Check")
    );
}

/// cas-503b: with one queue retry, a test that fails twice still fails its
/// shard and is named, by its libtest line or by nextest's `TRY 2 FAIL`
/// alone. A test that passed on its retry printed its first failure too; it
/// is not named.
// app-test #[test]
pub fn queue_retry_names_only_tests_that_failed_twice_cas_503b() {
    const RED: &str = "gates::registry_tests::every_registered_refusal_site_emits_its_code";
    const LOG: &str = "  TRY 1 FAIL [   0.473s] ( 587/2079) cas hub_clean_home_test::keeps_its_pid
--- TRY 1 STDOUT:        cas hub_clean_home_test::keeps_its_pid ---
test hub_clean_home_test::keeps_its_pid ... FAILED
  TRY 1 FAIL [  26.806s] ( 224/2079) cas gates::registry_tests::every_registered_refusal_site_emits_its_code
test gates::registry_tests::every_registered_refusal_site_emits_its_code ... FAILED
  TRY 2 PASS [   0.401s] ( 587/2079) cas hub_clean_home_test::keeps_its_pid
  TRY 2 FAIL [  27.001s] ( 224/2079) cas gates::registry_tests::every_registered_refusal_site_emits_its_code
     Summary [ 300.000s] 2079 tests run: 2078 passed (1 flaky), 1 failed, 0 skipped
   FLAKY 2/2 [   0.401s] ( 587/2079) cas hub_clean_home_test::keeps_its_pid
  TRY 2 FAIL [  27.001s] ( 224/2079) cas gates::registry_tests::every_registered_refusal_site_emits_its_code
";
    let shard = Fake { job: Some("Fast Validation — suite shard 2/3"), log: Some(LOG), ..Fake::default() };
    let lookups = FailedRunLookups::default();
    lookups.failing_job(&shard, Some(9));
    assert_eq!(lookups.failing_test_names(Some(9)), [RED]);
    let status_only: String = LOG.lines().filter(|line| !line.starts_with("test ")).map(|line| format!("{line}\n")).collect();
    assert_eq!(crate::factory::daemon::runtime::ci_watch::failing_tests(&status_only).collect::<Vec<_>>(), [RED]);
}

// app-test #[test]
pub fn failing_job_degrades_to_none_without_a_run_or_a_readable_job() {
    let job = Fake {
        job: Some("macOS Check"),
        step: None,
        log: None,
        ..Fake::default()
    };
    assert_eq!(
        failing_job(&job, None),
        None,
        "a dequeue with no failed run names no job"
    );
    let offline = Fake {
        job: None,
        step: None,
        log: None,
        ..Fake::default()
    };
    assert_eq!(
        failing_job(&offline, Some(1)),
        None,
        "a lookup error never drops the wake"
    );
}

// app-test #[test]
pub fn supervisor_prs_track_open_epics_on_epic_branches_only() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    for (id, task_type, status, branch) in [
        (
            "cas-epic",
            cas_types::TaskType::Epic,
            cas_types::TaskStatus::InProgress,
            Some("epic/release"),
        ),
        (
            "cas-done",
            cas_types::TaskType::Epic,
            cas_types::TaskStatus::Closed,
            Some("epic/old"),
        ),
        (
            "cas-plain",
            cas_types::TaskType::Epic,
            cas_types::TaskStatus::Open,
            Some("main"),
        ),
        (
            "cas-task",
            cas_types::TaskType::Task,
            cas_types::TaskStatus::Open,
            Some("epic/not-an-epic"),
        ),
    ] {
        let mut task = cas_types::Task::new(id.to_string(), id.to_string());
        task.task_type = task_type;
        task.status = status;
        task.branch = branch.map(str::to_string);
        store.add(&task).unwrap();
    }
    assert_eq!(
        supervisor_prs(&cas_dir),
        vec![SupervisorPr {
            task_id: "cas-epic".to_string(),
            branch: "epic/release".to_string()
        }]
    );
}

/// cas-f2ea: the entry ahead counts as the possible cause when it failed the
/// same job, is still running, or cannot be read; only a clear entry ahead or
/// one that failed a different job lets this run spend the repair cycle.
// app-test #[test]
pub fn ahead_may_be_cause_blames_same_job_running_or_unreadable_entries_ahead() {
    use crate::factory::daemon::runtime::ci_watch::AheadEntry;
    let blamed = |ahead_job, ahead| {
        let transport = Fake { job: Some("Rust Suite"), ahead: ahead_job, ..Fake::default() };
        FailedRunLookups::default().ahead_may_be_cause(&transport, Some(1), ahead)
    };
    assert!(blamed(Some("Rust Suite"), AheadEntry::Failed(2)), "same job ahead");
    assert!(!blamed(Some("macOS Check"), AheadEntry::Failed(2)), "different job ahead");
    assert!(blamed(None, AheadEntry::Failed(2)), "unreadable job ahead");
    assert!(blamed(None, AheadEntry::Unknown), "entry ahead still running");
    assert!(!blamed(None, AheadEntry::Clear), "no failed entry ahead");
}

// app-test #[test]
pub fn deliveries_skip_a_parked_task_whose_pr_merge_is_recorded_cas_c24e() {
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    // GH #2282: a PR into develop is observed like one into main.
    for (id, merged, target) in [("cas-develop-pr", false, "develop"), ("cas-open-pr", false, "main"), ("cas-merged-pr", true, "main")] {
        let mut task = cas_types::Task::new(id.to_string(), id.to_string());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.assignee = Some(format!("worker-{id}"));
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:fixture".to_string(),
            target_branch: target.to_string(),
        });
        task.deliverables.delivery_pr_number = Some(7);
        if merged {
            task.deliverables.delivery_pr_merge_commit = Some("merge-tip".to_string());
            task.deliverables.delivery_pr_merged_at = Some(chrono::Utc::now());
        }
        store.add(&task).unwrap();
    }
    let mut polled: Vec<_> = awaiting_merge_deliveries(&cas_dir).into_iter().map(|d| d.task_id).collect();
    polled.sort();
    assert_eq!(polled, vec!["cas-develop-pr".to_string(), "cas-open-pr".to_string()], "a landed PR is not polled again");
}

/// cas-dab7: Nov 30's ejections. Run 46458709259 lost its hosted runner and
/// PR #2673 was removed for `checks_timed_out`; each goes back in the queue
/// once per head without waking anyone. A red test never does, and a second
/// exit on the same head, or a requeue GitHub refuses, is relayed.
// app-test #[test]
pub fn infra_only_queue_exit_requeues_once_per_head_cas_dab7() {
    use crate::factory::daemon::runtime::ci_watch::{AheadEntry, MergeQueueEjection};
    const LOST: &str = "The hosted runner lost communication with the server. Anything in your workflow that terminates the runner process, starves it for CPU/Memory, or blocks its network access can cause this error.";
    let temp = tempfile::TempDir::new().unwrap();
    let cas_dir = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = crate::store::open_task_store_cached(&cas_dir).unwrap();
    store.add(&cas_types::Task::new("cas-pr".to_string(), "parked".to_string())).unwrap();
    let exit = |run: Option<u64>, reason: Option<&str>, at: &str| MergeQueueEjection {
        task_id: "cas-pr".to_string(),
        worker: "w".to_string(),
        pr_number: 2667,
        failed_run_id: run,
        occurrence: format!("queue-exit:{at}"),
        head_sha: "b151f79b1".to_string(),
        ahead: AheadEntry::Clear,
        removal_reason: reason.map(str::to_string),
        infra_cause: None,
    };
    let lost = Fake { job: Some("suite archive build"), annotations: &[LOST], ..Fake::default() };
    let lookups = FailedRunLookups::default();
    let mut runner_lost = exit(Some(46458709259), Some("failed_checks"), "17:06:56Z");
    runner_lost.infra_cause = lookups.infra_cause(&lost, &runner_lost);
    assert!(runner_lost.infra_cause.is_some());

    const DOWNLOAD_LOG: &str = include_str!("fixtures/gh-log-failed-46538880750.txt");
    let download = Fake { job: Some("Merge queue proof / Fast Validation — doctests"), log: Some(DOWNLOAD_LOG), ..Fake::default() };
    let mut download_failed = exit(Some(46538880750), Some("failed_checks"), "23:45:42Z");
    lookups.failing_job(&download, download_failed.failed_run_id);
    download_failed.infra_cause = lookups.infra_cause(&download, &download_failed);
    assert!(download_failed.infra_cause.is_some());
    assert_eq!(download.log_reads.get(), 1);

    // A red test is the PR's own failure, whatever else the run reports.
    const LOG: &str = include_str!("fixtures/gh-log-failed-44882742591.txt");
    let red = Fake { job: Some("Rust Suite"), log: Some(LOG), annotations: &[LOST], ..Fake::default() };
    let red_lookups = FailedRunLookups::default();
    red_lookups.failing_job(&red, Some(7));
    assert_eq!(red_lookups.infra_cause(&red, &exit(Some(7), Some("failed_checks"), "1")), None);
    for log in [format!("{DOWNLOAD_LOG}\n{LOG}"), DOWNLOAD_LOG.replace("618", "404"), DOWNLOAD_LOG.replace("exit code 22", "exit code 1")] {
        let other = Fake { log: Some(&log), ..Fake::default() };
        assert_eq!(FailedRunLookups::default().infra_cause(&other, &download_failed), None);
    }
    // cas-e722: unless every red test is a known flake seen failing elsewhere.
    const FLAKES: [&str; 2] = [
        "gates::registry_tests::every_registered_refusal_site_emits_its_code",
        "mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::retargeted_remote_only_epic_parks_unmerged_delivery_cas_1cc7",
    ];
    let flaky = |flakes: &'static [&'static str]| {
        let transport = Fake { job: Some("Rust Suite"), log: Some(LOG), flakes, ..Fake::default() };
        let lookups = FailedRunLookups::default();
        lookups.failing_job(&transport, Some(7));
        lookups.infra_cause(&transport, &exit(Some(7), Some("failed_checks"), "1"))
    };
    assert!(flaky(&FLAKES).is_some(), "every red test is a known flake");
    assert_eq!(flaky(&FLAKES[..1]), None, "one red test that is not a known flake is the PR's");
    let plain = Fake { job: Some("Rust Suite"), annotations: &["Process completed with exit code 100."], ..Fake::default() };
    assert_eq!(FailedRunLookups::default().infra_cause(&plain, &exit(Some(8), Some("failed_checks"), "1")), None);

    let requeued = std::cell::RefCell::new(Vec::new());
    let run = |ejections: Vec<MergeQueueEjection>, refuse: bool| {
        let tagged = ejections.into_iter().map(|e| (e, None, false)).collect();
        requeue_infra_exits(&cas_dir, tagged, |pr, head| {
            requeued.borrow_mut().push((pr, head.to_string()));
            if refuse { Err(CiWatchError::Unavailable("refused".to_string())) } else { Ok(()) }
        }).len()
    };
    assert_eq!(run(vec![download_failed.clone()], false), 0, "requeued, not relayed");
    assert_eq!(run(vec![download_failed], false), 0, "a repeat poll of that exit stays quiet");
    let mut again = exit(Some(46482927938), Some("failed_checks"), "18:40:00Z");
    again.infra_cause = runner_lost.infra_cause.clone();
    assert_eq!(run(vec![again], false), 1, "a second exit on the head is relayed");
    assert_eq!(*requeued.borrow(), vec![(2667, "b151f79b1".to_string())]);

    // PR #2673: the check timed out and no run failed.
    let mut timed_out = exit(None, Some("checks_timed_out"), "17:40:55Z");
    timed_out.pr_number = 2673;
    timed_out.infra_cause = FailedRunLookups::default().infra_cause(&plain, &timed_out);
    assert!(timed_out.infra_cause.is_some());
    assert_eq!(run(vec![timed_out.clone()], true), 1, "a refused requeue is relayed");
    assert_eq!(run(vec![timed_out], false), 0);
    assert_eq!(requeued.borrow().len(), 3);
}
