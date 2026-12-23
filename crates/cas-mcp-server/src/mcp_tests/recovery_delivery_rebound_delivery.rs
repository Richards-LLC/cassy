//! `recovery_delivery_rebound_delivery` tests that need nothing from the `cas` application.

use crate::test_fixtures::recovery_delivery::*;
use crate::tools::core::task::lifecycle::close_ops::close_measured_factory_branch;
use crate::store::open_task_store;
use crate::test_env_guard::TestEnvGuard;
use rmcp::handler::server::wrapper::Parameters;
use crate::CasCore;
use crate::tools::core::task::lifecycle::close_ops::task_attribution;

/// GH #1988 (cas-f45f): a replacement lane imports the task's reviewed
/// hotfix with `--no-ff`. One imported commit is another task's reused red
/// test, which the supervisor granted. The rebind's delivery read must find
/// the merge, not drop it for that granted commit.
#[tokio::test]
async fn granted_commit_inside_no_ff_import_keeps_the_merge_gh1988() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let repo = f.dir.path();
    let cas_dir = repo.join(".cas");
    let tasks = open_task_store(&cas_dir).unwrap();
    let base = git(repo, &["rev-parse", "main"]);
    git(repo, &["switch", "-qc", "hotfix", "main"]);
    let reused = commit_file(repo, "red.rs", "test(cas-f4a2): replay the folded member");
    commit_file(repo, "fix.rs", "fix(cas-c6e1-fixture): judge own paths by net range");
    git(repo, &["switch", "-q", "main"]);
    git(&f.worker_path, &["reset", "-q", "--hard", "main"]);
    git(&f.worker_path, &["merge", "-q", "--no-ff", "hotfix", "-m", "Merge cas-c6e1-fixture repair"]);
    let merge = git(&f.worker_path, &["rev-parse", "HEAD"]);
    let task = start_on_lane(tasks.as_ref(), &base);
    assert!(task_attribution::started_delivery(repo, &task).is_err(), "ungranted import refuses");

    env.set("CAS_AGENT_ROLE", "supervisor");
    let supervisor = CasCore::with_daemon(cas_dir.clone(), None, None);
    supervisor.set_agent_id_for_testing("supervisor-session".into());
    supervisor.cas_task_request_changes(Parameters(crate::tools::TaskRequestChangesRequest { class_audit: None,
        id: TASK.into(),
        reason: format!("Reuse the red test merge_source={reused}"),
    })).await.unwrap();
    let granted = tasks.get(TASK).unwrap();
    let delivery = task_attribution::started_delivery(repo, &granted).unwrap().unwrap();
    assert_eq!(delivery.commits, vec![merge.clone()]);
    // Exercise rebind itself, including its branch/checkout/lease fences.
    let replacement = format!("{BRANCH}-{TASK}-recovery");
    git(&f.worker_path, &["switch", "-qc", &replacement]);
    supervisor.rebind_task_branch(TASK, &replacement, "Approve the authorized merged repair").unwrap();
    let rebound = tasks.get(TASK).unwrap();
    assert_eq!(rebound.deliverables.factory_branch_start.unwrap().branch, replacement);
    assert_eq!(git(&f.worker_path, &["rev-parse", "HEAD"]), merge);
}

/// GH #1888 (cas-f45f): the returned task's start records the worker lane,
/// while task start cut an empty `factory/<worker>-<task>` ref at the target
/// tip and checked it out. A ref merely named for the task is not its
/// delivery: close checks measure the recorded lane.
#[tokio::test]
async fn empty_per_task_ref_does_not_replace_the_recorded_lane_gh1888() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let repo = f.dir.path();
    let tasks = open_task_store(&repo.join(".cas")).unwrap();
    let task = start_on_lane(tasks.as_ref(), &git(repo, &["rev-parse", "main"]));
    let per_task = crate::factory_isolation::worker_task_branch(WORKER, TASK);
    git(&f.worker_path, &["switch", "-qc", &per_task, "main"]);
    assert_eq!(close_measured_factory_branch(repo, &task, WORKER), BRANCH);
}
