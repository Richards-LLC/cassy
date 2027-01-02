//! `factory_capacity_wait` through the `cas` application: a wait binds to
//! its worker's task through the host's assignee match.

use crate::factory_capacity_wait::*;
use crate::store::{open_agent_store, open_prompt_queue_store, open_supervisor_queue_store, open_task_store};
use cas_types::{Agent, AgentRole, Task, TaskStatus};
use chrono::{Duration, Utc};
use std::path::PathBuf;

/// Scans until the background inventory arrives and a pass reports it.
fn reconcile_measured(root: &std::path::Path, session: &str, now: chrono::DateTime<Utc>) -> usize {
    let started = std::time::Instant::now();
    loop {
        let notified = reconcile(root, Some(session), now).unwrap();
        if notified > 0 { return notified; }
        assert!(started.elapsed() < std::time::Duration::from_secs(30), "no inventory arrived");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn capacity_notices_aggregate_disk_and_silence_priority_queue_cas_ed71() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let agents = open_agent_store(&root).unwrap();
    agents.init().unwrap();
    let tasks = open_task_store(&root).unwrap();
    tasks.init().unwrap();
    let mut supervisor = Agent::new_with_role("capacity-lead".into(), "capacity-lead".into(), AgentRole::Supervisor);
    supervisor.factory_session = Some("capacity-session".into());
    agents.register(&supervisor).unwrap();
    let now = Utc::now();
    let mut repos = Vec::new();
    for name in ["capacity-first", "capacity-second"] {
        let mut worker = Agent::new_with_role(name.into(), name.into(), AgentRole::Worker);
        worker.factory_session = supervisor.factory_session.clone();
        agents.register(&worker).unwrap();
        let mut task = Task::new(format!("cas-{name}"), "capacity fixture".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(name.into());
        tasks.add(&task).unwrap();
        agents.try_claim(&task.id, name, 7200, Some("working")).unwrap();
        let repo = root.join("worktrees").join(name);
        std::fs::create_dir_all(&repo).unwrap();
        record_refusal_with_kind(&root, &repo, "priority_fixture", CapacityKind::PriorityQueue, now).unwrap();
        repos.push(repo);
    }
    let later = now + Duration::minutes(25);
    let notices = open_supervisor_queue_store(&root).unwrap();
    assert_eq!(reconcile_with_inventory(&root, Some("capacity-session"), later,
        || panic!("a priority queue has no disk inventory to inspect")).unwrap(), 0);
    assert_eq!(notices.pending_count("capacity-lead").unwrap(), 0);
    // Old wait records have no typed cause; wait for a retry to classify
    // them rather than turning unknown legacy queues into fresh pages.
    let first = path(&root, "capacity-first");
    let mut legacy: serde_json::Value = serde_json::from_slice(&std::fs::read(&first).unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("kind");
    std::fs::write(first, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert_eq!(reconcile(&root, Some("capacity-session"), later).unwrap(), 0);
    for repo in &repos {
        record_refusal_with_kind(&root, repo, "disk_fixture", CapacityKind::Disk, later).unwrap();
    }
    let inventory = |bytes| Ok(Some(ReclaimableCaches { caches: vec![(PathBuf::from("/fixture/retired-cache"), bytes)], complete: true, ..Default::default() }));
    assert_eq!(reconcile_with_inventory(&root, Some("capacity-session"), later, || inventory(10)).unwrap(), 1);
    assert_eq!(notices.pending_count("capacity-lead").unwrap(), 1);
    let prompts = open_prompt_queue_store(&root).unwrap().peek_all(100).unwrap();
    let prompt = &prompts.iter().find(|prompt| prompt.source.starts_with("supervisor-notice:")).unwrap().prompt;
    for name in ["capacity-first", "capacity-second", "/fixture/retired-cache"] {
        assert!(prompt.contains(name)); // Fixture identities, not human-readable wording.
    }
    assert!(prompt.contains("disk_available="));
    // One worker can finish a build and rejoin while another still
    // waits: the waiting set and pressure episode have not changed.
    admitted(&root, &repos[1]).unwrap();
    record_refusal_with_kind(&root, &repos[1], "disk_fixture", CapacityKind::Disk, later).unwrap();
    assert_eq!(reconcile_with_inventory(&root, Some("capacity-session"), later, || inventory(10)).unwrap(), 0);
    // Same snapshot after another deadline (or daemon restart) is quiet.
    assert_eq!(reconcile_with_inventory(&root, Some("capacity-session"), later + Duration::minutes(21), || inventory(10)).unwrap(), 0);
    let later = later + Duration::minutes(21);
    assert_eq!(reconcile_with_inventory(&root, Some("capacity-session"), later, || inventory(20)).unwrap(), 1);
    admitted(&root, &repos[1]).unwrap();
    assert_eq!(reconcile_with_inventory(&root, Some("capacity-session"), later, || inventory(20)).unwrap(), 1);
    assert_eq!(notices.pending_count("capacity-lead").unwrap(), 3);
    // A resolved episode can later recur with an identical waiting set.
    admitted(&root, &repos[0]).unwrap();
    assert_eq!(reconcile_with_inventory(&root, Some("capacity-session"), later, || inventory(20)).unwrap(), 0);
    record_refusal_with_kind(&root, &repos[0], "disk_fixture", CapacityKind::Disk, later).unwrap();
    assert_eq!(reconcile_with_inventory(&root, Some("capacity-session"), later + Duration::minutes(25), || inventory(20)).unwrap(), 1);
    assert_eq!(notices.pending_count("capacity-lead").unwrap(), 4);
    // Walk the production read-only inventory too: this fixture has no
    // target caches, so its complete zero-byte snapshot is a real change.
    assert_eq!(reconcile_measured(&root, "capacity-session", later + Duration::minutes(25)), 1);
    assert_eq!(notices.pending_count("capacity-lead").unwrap(), 5);
    // Admission can finish an episode between daemon scans. An identical
    // worker set in a fresh wait must still get its new episode notice.
    let restart = later + Duration::minutes(25);
    admitted(&root, &repos[0]).unwrap();
    record_refusal_with_kind(&root, &repos[0], "disk_fixture", CapacityKind::Disk, restart).unwrap();
    assert_eq!(reconcile_with_inventory(&root, Some("capacity-session"), restart + Duration::minutes(25), || inventory(0)).unwrap(), 1);
    assert_eq!(notices.pending_count("capacity-lead").unwrap(), 6);
}

/// A disk wait nothing can end by itself reaches the supervisor in 5 minutes.
#[test]
fn disk_wait_with_nothing_building_escalates_early_cas_9d54() {
    use fs2::FileExt;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    let repo = root.join("worktrees/waiter");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(root.join("worker-check-slots")).unwrap();
    let agents = open_agent_store(&root).unwrap();
    agents.init().unwrap();
    let tasks = open_task_store(&root).unwrap();
    tasks.init().unwrap();
    agents.register(&Agent::new_with_role("waiter".into(), "waiter".into(), AgentRole::Worker)).unwrap();
    let mut task = Task::new("cas-waiter".into(), "capacity fixture".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("waiter".into());
    tasks.add(&task).unwrap();
    agents.try_claim(&task.id, "waiter", 7200, Some("working")).unwrap();
    let now = Utc::now();
    record_refusal_with_kind(&root, &repo, "disk_fixture", CapacityKind::Disk, now).unwrap();
    let notices = |minutes| reconcile_with_inventory(&root, None, now + Duration::minutes(minutes), || Ok(Some(Default::default()))).unwrap();

    let builder = std::fs::File::create(root.join("worker-check-slots/slot-0.lock")).unwrap();
    builder.lock_exclusive().unwrap();
    assert_eq!(notices(5), 0, "a running build may free the disk");
    drop(builder);
    assert_eq!(notices(4), 0);
    assert_eq!(notices(5), 1);
}

#[test]
fn disk_notice_counts_review_scratch_in_the_reclaimable_total_cas_7a37() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().canonicalize().unwrap();
    let root = project.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").args(args).current_dir(&project).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "test@cas"]);
    git(&["config", "user.name", "CAS Test"]);
    std::fs::write(project.join("README"), "initial\n").unwrap();
    std::fs::create_dir_all(project.join(".git/info")).unwrap();
    std::fs::write(project.join(".git/info/exclude"), "target/\n.cas/\n").unwrap();
    git(&["add", "README"]);
    git(&["commit", "-m", "initial"]);
    let head = git(&["rev-parse", "HEAD"]);

    let agents = open_agent_store(&root).unwrap();
    agents.init().unwrap();
    let tasks = open_task_store(&root).unwrap();
    tasks.init().unwrap();
    let mut lead = Agent::new_with_role("scratch-lead".into(), "scratch-lead".into(), AgentRole::Supervisor);
    lead.factory_session = Some("scratch-session".into());
    agents.register(&lead).unwrap();
    let now = Utc::now();
    let name = "scratch-worker";
    let mut worker = Agent::new_with_role(name.into(), name.into(), AgentRole::Worker);
    worker.factory_session = lead.factory_session.clone();
    agents.register(&worker).unwrap();
    let mut task = Task::new("cas-scratch-worker".into(), "capacity fixture".into());
    task.status = TaskStatus::InProgress;
    task.assignee = Some(name.into());
    tasks.add(&task).unwrap();
    agents.try_claim(&task.id, name, 7200, Some("working")).unwrap();
    let repo = root.join("worktrees").join(name);
    std::fs::create_dir_all(&repo).unwrap();
    record_refusal_with_kind(&root, &repo, "disk_fixture", CapacityKind::Disk, now).unwrap();

    // A finished task's review walk with its build output in place and no
    // staged trash: the verdict-time handoff has not moved it.
    let mut reviewed = Task::new("cas-reviewed".into(), "reviewed".into());
    reviewed.status = TaskStatus::Closed;
    tasks.add(&reviewed).unwrap();
    let walk = crate::factory_review_scratch::create_candidate(&root, &project, &reviewed.id, &head).unwrap();
    std::fs::create_dir_all(walk.path.join("target/debug")).unwrap();
    std::fs::write(walk.path.join("target/debug/output"), b"regenerable").unwrap();
    drop(walk);

    let later = now + Duration::minutes(25);
    assert_eq!(reconcile_measured(&root, "scratch-session", later), 1);
    let notice = read_pressure(&root).unwrap().into_values().next().expect("pressure episode");
    assert_eq!(notice.reclaimable_bytes, Some(11));
}

/// #3012: on Jan 2 a disk wait re-measured the caches on every reminder scan
/// and held the daemon's store writer for 595 of 600 seconds.
#[test]
fn a_slow_disk_inventory_never_holds_the_scan_that_needs_it() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SCANS: AtomicUsize = AtomicUsize::new(0);
    let temp = tempfile::tempdir().unwrap();
    let slow = |_: &std::path::Path| {
        SCANS.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_secs(2));
        Ok(ReclaimableCaches { complete: true, ..Default::default() })
    };
    let started = std::time::Instant::now();
    let mut longest = std::time::Duration::ZERO;
    let measured = loop {
        let pass = std::time::Instant::now();
        let answer = background_inventory(temp.path(), slow).unwrap();
        longest = longest.max(pass.elapsed());
        if let Some(inventory) = answer { break inventory; }
        assert!(started.elapsed() < std::time::Duration::from_secs(30), "no inventory arrived");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(measured.complete);
    assert!(longest < std::time::Duration::from_secs(1), "a scan waited {longest:?}");
    assert!(background_inventory(temp.path(), slow).unwrap().is_some());
    assert_eq!(SCANS.load(Ordering::SeqCst), 1, "scans share one measurement");
}
