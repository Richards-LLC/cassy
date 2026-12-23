//! `factory_worker_check_capacity` tests that need nothing from the `cas` application.

use crate::test_fixtures::factory_worker_check::*;

use crate::factory_worker_check::*;
use crate::bounded_process::Command;
use fs2::FileExt;
use std::fs::File;
use std::path::{Path, PathBuf};
use crate::test_fixtures::factory_worker_check_capacity::*;

#[cfg(unix)]
#[test]
fn capacity_binding_skips_missing_task_lease_cas_2083() {
    use crate::store::{open_agent_store, open_task_store};
    use cas_types::{Priority, TaskStatus};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = capacity_test_root(dir.path(), 1);
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    register_capacity_worker(
        &root,
        "worker-id",
        "worker",
        "cas-live",
        Priority::MEDIUM,
        &repo,
    );
    let agents = open_agent_store(&root).unwrap();
    agents
        .try_claim("cas-missing", "worker-id", 3600, Some("orphaned lease"))
        .unwrap();
    let wait = crate::factory_capacity_wait::record_refusal(
        &root,
        &repo,
        "fixture capacity refusal",
        chrono::Utc::now(),
    )
    .expect("missing task leases are skipped")
    .unwrap();
    assert_eq!(wait.task_id, "cas-live");
    assert!(
        agents.get_lease("cas-missing").unwrap().is_some(),
        "scanning does not mutate leases"
    );
    assert_eq!(
        open_task_store(&root)
            .unwrap()
            .get("cas-live")
            .unwrap()
            .status,
        TaskStatus::InProgress
    );
}

#[test]
fn builder_cap_refusal_never_takes_the_index_lock_cas_39f3() {
    use std::os::unix::fs::MetadataExt;
    let _env =
        crate::test_env_guard::TestEnvGuard::with_vars(&[("CAS_FACTORY_BUILD_GUARD", "off")]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "[factory]\nmax_concurrent_builders = 1\n").unwrap();
    let repo = root.join("worktrees/worker-39f3");
    fixture_commit(&repo);
    std::fs::create_dir(repo.join("target")).unwrap();
    // Stat-dirty but content-clean: a plain `git status` would refresh
    // and rewrite the index here.
    std::fs::File::options()
        .write(true)
        .open(repo.join(".gitignore"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(30))
        .unwrap();
    let index = repo.join(".git/index");
    let before = std::fs::metadata(&index).unwrap().ino();
    let slots = root.join("worker-check-slots");
    std::fs::create_dir_all(&slots).unwrap();
    let _held = acquire_slot(&slots, 1).unwrap();

    let args: Vec<String> = ["-p", "cas", "--lib"].iter().map(|arg| arg.to_string()).collect();
    let error = execute_at(&root, &args, &repo, Path::new("/nonexistent/cargo"))
        .expect_err("the only builder slot is held");
    assert!(error.to_string().contains("max_concurrent_builders=1"), "{error}");
    assert!(!repo.join(".git/index.lock").exists(), "the refusal left an index.lock");
    assert_eq!(
        std::fs::metadata(&index).unwrap().ino(),
        before,
        "the runner rewrote the index (took the optional index lock)"
    );
    // cas-45cd (GH #2165): a capacity-wait retry of a named test at an
    // unchanged tip is refused before any changed-test classification.
    let named: Vec<String> = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(capacity_wait)"]
        .iter().map(|arg| arg.to_string()).collect();
    stability::rust::CLASSIFICATIONS.set(0);
    for _ in 0..2 {
        let error = execute_at(&root, &named, &repo, Path::new("/nonexistent/cargo"))
            .expect_err("the only builder slot is held");
        assert!(error.to_string().contains("max_concurrent_builders=1"), "{error}");
    }
    assert_eq!(stability::rust::CLASSIFICATIONS.get(), 0, "capacity refusal classified changed tests first");
}

/// cas-a8dc: a slot is an flock on an open file description. A child
/// that another test thread forks holds a copy of every descriptor until
/// it execs (O_CLOEXEC closes it only then), so under a parallel
/// `cargo test` the slot could stay held past `drop(first)`. The body runs
/// alone in a re-executed test process, where nothing else forks.
#[test]
fn slots_enforce_cap_and_release_when_closed() {
    const CHILD: &str = "CAS_WORKER_SLOT_CAP_CHILD";
    const NAME: &str = "workflow_tests::factory_worker_check_capacity::slots_enforce_cap_and_release_when_closed";
    if std::env::var_os(CHILD).is_some() {
        let dir = tempfile::tempdir().unwrap();
        let first = acquire_slot(dir.path(), 2).unwrap();
        let second = acquire_slot(dir.path(), 2).unwrap();
        let refusal = acquire_slot(dir.path(), 2).unwrap_err().to_string();

        assert!(refusal.contains("max_concurrent_builders=2"), "{refusal}");
        drop(first);
        assert!(acquire_slot(dir.path(), 2).is_ok());
        drop(second);
        assert!(acquire_slot(dir.path(), 0).is_err());
        return;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), NAME);
}

#[cfg(unix)]
#[test]
fn daemon_grandchild_cannot_retain_slot_after_runner_exit() {
    const FIXTURE: &str = "CAS_WORKER_SLOT_DAEMON_FIXTURE";
    if let Some(root) = std::env::var_os(FIXTURE) {
        let root = PathBuf::from(root);
        let _slot = acquire_slot(&root, 1).unwrap();
        let lane = lock_file(&root.join("lane.lock")).unwrap();
        lane.lock_exclusive().unwrap();
        // Model a compiler wrapper which starts a long-lived daemon.
        let status = Command::new("sh")
            .args([
                "-c",
                "sleep 2 >/dev/null 2>&1 & echo $! > \"$1/grandchild.pid\"",
                "fixture",
            ])
            .arg(&root)
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "workflow_tests::factory_worker_check_capacity::daemon_grandchild_cannot_retain_slot_after_runner_exit", "--nocapture"])
        .env(FIXTURE, dir.path()).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    crate::test_child::assert_passed(
        &String::from_utf8_lossy(&output.stdout),
        "workflow_tests::factory_worker_check_capacity::daemon_grandchild_cannot_retain_slot_after_runner_exit",
    );
    let pid: i32 = std::fs::read_to_string(dir.path().join("grandchild.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal zero only observes the fixture's captured child PID.
    let live = unsafe { libc::kill(pid, 0) } == 0;
    let slot_available = acquire_slot(dir.path(), 1).is_ok();
    let lane = lock_file(&dir.path().join("lane.lock")).unwrap();
    let lane_available = lane.try_lock_exclusive().is_ok();
    // Stop only the grandchild PID captured by this fixture.
    let _ = Command::new("kill").arg(pid.to_string()).status();
    assert!(live, "daemon must still be live after the runner exits");
    assert!(slot_available, "daemon must not retain the builder slot");
    assert!(lane_available, "daemon must not retain the lane lock");
}
