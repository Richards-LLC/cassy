use super::*;
use crate::factory_target_cache::retirement::*;
use fs2::FileExt;
use std::io;
pub(super) use cas_workflow::test_fixtures::factory_target_cache_retirement::*;
use cas_workflow::test_fixtures::factory_target_cache_retirement::fixture;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn fresh_worker_reclaims_kept_predecessor_slot_cas_10cd() {
    use cas_types::{Agent, AgentRole, AgentStatus, Task};
    use std::io::Read;
    use crate::bounded_process::Command;
    use std::process::Stdio;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, root, predecessor, _) = fixture();
    let root = root.canonicalize().unwrap();
    let predecessor = predecessor.canonicalize().unwrap();
    let successor = root.join("worktrees/successor");
    let origin = temp.path().join("origin.git");
    fs::create_dir(&origin).unwrap();
    git(&origin, &["init", "--bare", "-q"]);
    git(
        &predecessor,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&predecessor, &["push", "-qu", "origin", "HEAD"]);
    git(
        root.parent().unwrap(),
        &["worktree", "add", "-qb", "factory/successor", successor.to_str().unwrap()],
    );
    let artifacts_base = temp.path().join("artifacts");
    fs::write(
        root.join("config.toml"),
        format!("[factory]\nartifacts_root = {artifacts_base:?}\n"),
    ).unwrap();
    let (_, unsafe_worktree) = crate::mcp::tools::service::factory_ops::shutdown_worktree_safety(&predecessor, false, &[]);
    assert!(!unsafe_worktree);

    let task_id = "cas-fixture";
    crate::store::open_task_store_local(&root).unwrap()
        .add(&Task::new(task_id.into(), "Repair task".into())).unwrap();
    let mut agent = Agent::new_with_role("retired-id".into(), "retired".into(), AgentRole::Worker);
    agent.status = AgentStatus::Shutdown;
    agent.metadata.insert("clone_path".into(), predecessor.to_str().unwrap().into());
    crate::store::open_agent_store(&root).unwrap().register(&agent).unwrap();
    owner::assign_slot(&root, &predecessor, Some(task_id)).unwrap();
    let target = crate::factory_scratch::worker_target_dir(&predecessor);
    let evidence = target.join("selected.log");
    fs::write(&evidence, b"worker evidence").unwrap();
    let prepare = || prepare_task_slot_for_launch(&root, &successor, task_id);

    let mut child = Command::new("sh")
        .args(["-c", "exec 3<\"$1\" || exit; printf ready; read -r ignored", "sh"])
        .arg(&evidence)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn().unwrap();
    let pgid = child.id();
    let mut ready = [0; 5];
    child.stdout.as_mut().unwrap().read_exact(&mut ready).unwrap();
    let while_live = prepare();
    let _ = child.wait().unwrap();
    assert_eq!(while_live.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert_eq!(crate::factory_scratch::worker_target_dir(&predecessor), target);
    assert!(evidence.is_file());

    let record = crate::ui::factory::process_groups::track(&root, &agent.name, "retired-session", pgid).unwrap();
    assert!(record.pid_starttime.is_none());
    prepare().unwrap();
    assert_eq!(crate::factory_scratch::worker_target_dir(&successor), target);
    assert_ne!(crate::factory_scratch::worker_target_dir(&predecessor), target);
    assert!(!evidence.exists());
    assert!(predecessor.join("source").is_file());
    let artifacts = crate::config::project_factory_artifacts_root(&root, &artifacts_base).join(task_id);
    assert!(WalkDir::new(artifacts).into_iter().flatten().any(|entry|
        entry.file_name() == "selected.log" && fs::read(entry.path()).unwrap() == b"worker evidence"));
}

/// A task handed off while its previous worker stays live, for example to
/// review: the preassigned successor launches on its own slot.
#[test]
fn preassigned_worker_gets_own_slot_beside_live_predecessor_cas_e83b() {
    use cas_types::{Agent, AgentRole, Task, TaskStatus};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, root, predecessor, _) = fixture();
    let root = root.canonicalize().unwrap();
    let predecessor = predecessor.canonicalize().unwrap();
    let successor = root.join("worktrees/successor");
    git(root.parent().unwrap(), &[
        "worktree", "add", "-qb", "factory/successor", successor.to_str().unwrap(),
    ]);
    let task_id = "cas-fixture";
    let agents = crate::store::open_agent_store(&root).unwrap();
    let register = |name: &str, path: &Path| {
        let mut agent = Agent::new_with_role(format!("{name}-id"), name.into(), AgentRole::Worker);
        agent.factory_session = Some("session".into());
        agent.metadata.insert("clone_path".into(), path.to_str().unwrap().into());
        agents.register(&agent).unwrap();
        agent
    };
    register("retired", &predecessor);
    owner::assign_slot(&root, &predecessor, Some(task_id)).unwrap();
    let target = crate::factory_scratch::worker_target_dir(&predecessor);
    let record_path = root.join("worker-target-owners")
        .join(format!("{}.json", owner::slot_key(&target).unwrap()));
    let record = fs::read(&record_path).unwrap();
    fs::write(target.join("selected.log"), b"worker evidence").unwrap();
    fs::write(predecessor.join("source"), b"unsaved edit").unwrap();
    fs::write(predecessor.join("untracked"), b"unsaved file").unwrap();

    prepare_task_slot_for_launch(&root, &successor, task_id).unwrap();

    let own_target = crate::factory_scratch::worker_target_dir(&successor);
    assert!(owner::slot_key(&own_target).is_some() && own_target.is_dir());
    assert_ne!(own_target, target);
    let worker = register("successor", &successor);
    let mut task = Task::new(task_id.into(), "Handed-off task".into());
    task.assignee = Some(worker.name.clone());
    task.status = TaskStatus::InProgress;
    crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
    assert!(crate::worker_sandbox_profile::refresh_worker_launch(&root, &worker, task_id).is_none());
    assert!(crate::store::open_spawn_queue_store(&root).unwrap().peek(10).unwrap().is_empty(),
        "task start must not relaunch the worker");

    assert_eq!(crate::factory_scratch::worker_target_dir(&predecessor), target);
    assert_eq!(fs::read(&record_path).unwrap(), record, "live owner's provenance is unchanged");
    assert_eq!(fs::read(target.join("selected.log")).unwrap(), b"worker evidence");
    assert_eq!(fs::read(predecessor.join("source")).unwrap(), b"unsaved edit");
    assert_eq!(fs::read(predecessor.join("untracked")).unwrap(), b"unsaved file");
}

/// Two workers hold slots for one task and either one closes: the next worker
/// finds the closed slot whatever order the directory lists them in.
#[test]
fn closed_predecessor_slot_is_found_beside_a_live_one_cas_e83b() {
    use cas_types::{Agent, AgentRole, AgentStatus, Task, TaskStatus};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, root, first, _) = fixture();
    let root = root.canonicalize().unwrap();
    let first = first.canonicalize().unwrap();
    let second = root.join("worktrees/second");
    let third = root.join("worktrees/third");
    for (path, branch) in [(&second, "factory/second"), (&third, "factory/third")] {
        git(root.parent().unwrap(), &["worktree", "add", "-qb", branch, path.to_str().unwrap()]);
    }
    fs::write(root.join("config.toml"), format!(
        "[factory]\nartifacts_root = {:?}\n", temp.path().join("artifacts"),
    )).unwrap();
    let task_id = "cas-fixture";
    let agents = crate::store::open_agent_store(&root).unwrap();
    let register = |path: &Path, status: AgentStatus| {
        let name = path.file_name().unwrap().to_str().unwrap();
        let mut agent = Agent::new_with_role(format!("{name}-id"), name.into(), AgentRole::Worker);
        agent.status = status;
        agent.factory_session = Some("session".into());
        agent.metadata.insert("clone_path".into(), path.to_str().unwrap().into());
        agents.register(&agent).unwrap();
        agents.update(&agent).unwrap();
    };
    register(&first, AgentStatus::Active);
    for worker in [&first, &second] {
        prepare_task_slot_for_launch(&root, worker, task_id).unwrap();
    }
    let slot = |worker: &Path| crate::factory_scratch::worker_target_dir(worker);
    let (first_slot, second_slot) = (slot(&first), slot(&second));
    assert_ne!(first_slot, second_slot);

    let orders = [(&second, &first), (&first, &second)];
    for (live, closed) in orders {
        register(live, AgentStatus::Active);
        register(closed, AgentStatus::Shutdown);
        let _build = owner::acquire(&root, closed).unwrap().unwrap();
        let refused = prepare_task_slot_for_launch(&root, &third, task_id).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::WouldBlock, "closed slot still in use: {refused}");
    }

    register(&third, AgentStatus::Active);
    owner::assign_slot(&root, &third, None).unwrap();
    let mut task = Task::new(task_id.into(), "Handed-off task".into());
    task.assignee = Some("third".into());
    task.status = TaskStatus::InProgress;
    crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
    for (live, closed) in [orders[1], orders[0]] {
        register(live, AgentStatus::Active);
        register(closed, AgentStatus::Shutdown);
        assert!(owner::bind_task(&root, &third, task_id).unwrap(), "closed slot is available");
    }
    // A recycle stops the old harness before it hands the slot over.
    register(&third, AgentStatus::Shutdown);
    prepare_recycled_worker_slot(&root, &third, "session", "third").unwrap();
    assert_eq!(slot(&third), first_slot);
    assert_eq!(slot(&second), second_slot, "live owner keeps its slot");
    assert!(crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap().is_empty(),
        "no handoff-blocked alert");
}

/// Park, shut the worker down, request changes, respawn: a leftover process
/// naming the old checkout must not strand the task's slot.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn respawn_adopts_shut_down_predecessor_slot() {
    use cas_types::{Agent, AgentRole, AgentStatus};
    use std::io::Read;
    use crate::bounded_process::Command;
    use std::process::Stdio;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_temp, root, predecessor, _) = fixture();
    let root = root.canonicalize().unwrap();
    let predecessor = predecessor.canonicalize().unwrap();
    let successor = root.join("worktrees/successor");
    git(
        root.parent().unwrap(),
        &["worktree", "add", "-qb", "factory/successor", successor.to_str().unwrap()],
    );
    let task_id = "cas-fixture";
    let mut agent = Agent::new_with_role("retired-id".into(), "retired".into(), AgentRole::Worker);
    agent.status = AgentStatus::Shutdown;
    agent.metadata.insert("clone_path".into(), predecessor.to_str().unwrap().into());
    crate::store::open_agent_store(&root).unwrap().register(&agent).unwrap();
    owner::assign_slot(&root, &predecessor, Some(task_id)).unwrap();
    let target = crate::factory_scratch::worker_target_dir(&predecessor);
    let product = target.join("debug/warm");
    fs::create_dir_all(product.parent().unwrap()).unwrap();
    fs::write(&product, b"warm").unwrap();

    let mut leftover = Command::new("sh")
        .args(["-c", "printf ready; read -r ignored", "sh"])
        .arg(&predecessor)
        .current_dir(&predecessor)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn().unwrap();
    let mut ready = [0; 5];
    leftover.stdout.as_mut().unwrap().read_exact(&mut ready).unwrap();
    let respawn = prepare_task_slot_for_launch(&root, &successor, task_id);
    drop(leftover.stdin.take());
    leftover.wait().unwrap();

    respawn.unwrap();
    assert_eq!(crate::factory_scratch::worker_target_dir(&successor), target);
    assert_eq!(fs::read(product).unwrap(), b"warm");
}

#[test]
fn repair_worker_inherits_released_build_slot_cas_7962() {
    use cas_types::{Agent, AgentRole, Task, TaskStatus};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, root, worker, _) = fixture();
    let root = root.canonicalize().unwrap();
    let worker = worker.canonicalize().unwrap();
    let repair = root.join("worktrees/repair");
    let unrelated = root.join("worktrees/unrelated");
    let artifacts_base = temp.path().join("artifacts");
    fs::write(root.join("config.toml"), format!("[factory]\nartifacts_root = {:?}\n", artifacts_base)).unwrap();
    let task_id = "cas-fixture";
    let artifacts = crate::config::project_factory_artifacts_root(&root, &artifacts_base).join(task_id);
    for (path, branch) in [(&repair, "factory/repair"), (&unrelated, "factory/unrelated")] {
        git(root.parent().unwrap(), &[
            "worktree", "add", "-qb", branch, path.to_str().unwrap(),
        ]);
    }
    let task = Some(task_id);
    owner::assign_slot(&root, &worker, task).unwrap();
    let target = crate::factory_scratch::worker_target_dir(&worker);
    let product = target.join("debug/deps/libwarm.rmeta");
    fs::create_dir_all(product.parent().unwrap()).unwrap();
    fs::write(&product, b"warm").unwrap();
    fs::write(target.join("selected.log"), b"worker evidence").unwrap();
    let release = |worker: &Path| retire_idle_worker_for_tests(&root, worker, &artifacts, task).unwrap();

    let builder = owner::acquire(&root, &worker).unwrap().unwrap();
    assert!(!release(&worker));
    owner::assign_slot(&root, &unrelated, None).unwrap();
    assert_ne!(crate::factory_scratch::worker_target_dir(&unrelated), target);
    owner::assign_slot(&root, &repair, None).unwrap();
    let repair_target = crate::factory_scratch::worker_target_dir(&repair);
    assert_ne!(repair_target, target);
    drop(builder);
    assert!(release(&worker));

    let session = "repair-session";
    let mut repair_worker = Agent::new_with_role("repair-id".into(), "repair".into(), AgentRole::Worker);
    repair_worker.factory_session = Some(session.into());
    repair_worker.metadata.insert("clone_path".into(), repair.to_str().unwrap().into());
    let mut adopted = Task::new(task_id.into(), "Repair task".into());
    adopted.assignee = Some(repair_worker.name.clone());
    adopted.status = TaskStatus::InProgress;
    crate::store::open_task_store(&root).unwrap().add(&adopted).unwrap();

    let old_builder = owner::acquire(&root, &repair).unwrap().unwrap();
    assert!(crate::worker_sandbox_profile::relaunch_for_started_task(&root, &repair_worker, task_id).unwrap());
    let requests = crate::store::open_spawn_queue_store(&root).unwrap().peek(10).unwrap();
    assert!(requests.iter().any(|request| request.action == cas_store::SpawnAction::Recycle));
    let prepare = || prepare_recycled_worker_slot(&root, &repair, session, &repair_worker.name);
    assert_eq!(prepare().unwrap_err().downcast::<io::Error>().unwrap().kind(), io::ErrorKind::WouldBlock);
    assert_eq!(crate::factory_scratch::worker_target_dir(&repair), repair_target);
    drop(old_builder);
    prepare().unwrap();
    assert_eq!(crate::factory_scratch::worker_target_dir(&repair), target);
    let launch = cas_mux::worker_sandbox::LaunchInputs::default();
    assert_eq!(launch.checkout_scratch(&repair), vec![target.clone()]);
    assert_eq!(fs::read(product).unwrap(), b"warm");
    assert_ne!(crate::factory_scratch::worker_target_dir(&worker), target);
    assert!(!target.join("selected.log").exists());
    assert!(WalkDir::new(&artifacts).into_iter().flatten().any(|entry|
        entry.file_name() == "selected.log" && fs::read(entry.path()).unwrap() == b"worker evidence"));
}
#[test]
fn failed_predecessor_handoff_relaunches_once_then_keeps_successor_slot_cas_da95() {
    use cas_types::{Agent, AgentRole, AgentStatus, Task, TaskStatus};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, root, predecessor, _) = fixture();
    let root = root.canonicalize().unwrap();
    let predecessor = predecessor.canonicalize().unwrap();
    let successor = root.join("worktrees/successor");
    git(root.parent().unwrap(), &[
        "worktree", "add", "-qb", "factory/successor", successor.to_str().unwrap(),
    ]);
    fs::write(root.join("config.toml"), format!(
        "[factory]\nartifacts_root = {:?}\n", temp.path().join("artifacts"),
    )).unwrap();
    let task_id = "cas-fixture";
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut old = Agent::new_with_role("old-id".into(), "retired".into(), AgentRole::Worker);
    old.status = AgentStatus::Shutdown;
    old.factory_session = Some("old-session".into());
    old.metadata.insert("clone_path".into(), predecessor.to_str().unwrap().into());
    agents.register(&old).unwrap();
    owner::assign_slot(&root, &predecessor, Some(task_id)).unwrap();
    let target = crate::factory_scratch::worker_target_dir(&predecessor);
    let record_path = root.join("worker-target-owners")
        .join(format!("{}.json", owner::slot_key(&target).unwrap()));
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    record["pid"] = u32::MAX.into();
    record["active"] = false.into();
    fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    let dead_record = fs::read(&record_path).unwrap();
    fs::create_dir_all(target.join("debug")).unwrap();
    let cargo_lock = fs::File::create(target.join("debug/.cargo-lock")).unwrap();
    cargo_lock.lock_exclusive().unwrap();

    let mut worker = Agent::new_with_role("new-id".into(), "successor".into(), AgentRole::Worker);
    worker.factory_session = Some("new-session".into());
    worker.metadata.insert("clone_path".into(), successor.to_str().unwrap().into());
    agents.register(&worker).unwrap();
    owner::assign_slot(&root, &successor, None).unwrap();
    let own_target = crate::factory_scratch::worker_target_dir(&successor);
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = Task::new(task_id.into(), "Transferred task".into());
    task.assignee = Some(old.name.clone());
    tasks.add(&task).unwrap();
    task.assignee = Some(worker.name.clone());
    task.status = TaskStatus::InProgress;
    tasks.update(&task).unwrap();

    assert!(crate::worker_sandbox_profile::refresh_worker_launch(&root, &worker, task_id).is_some());
    let queue = crate::store::open_spawn_queue_store(&root).unwrap();
    let requests = queue.poll("new-session", 10).unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].action, cas_store::SpawnAction::Recycle);
    prepare_recycled_worker_slot(&root, &successor, "new-session", &worker.name).unwrap();
    queue.mark_processed(requests[0].id).unwrap();
    // A fresh harness registration must not forget the failed handoff.
    for attempt in 0..3 {
        worker.id = format!("relaunched-{attempt}");
        agents.register(&worker).unwrap();
        owner::assign_slot(&root, &successor, None).unwrap();
        assert!(crate::worker_sandbox_profile::refresh_worker_launch(&root, &worker, task_id).is_none());
        prepare_recycled_worker_slot(&root, &successor, "new-session", &worker.name).unwrap();
    }
    assert!(queue.peek(10).unwrap().is_empty(), "at most one relaunch");
    assert_eq!(crate::factory_scratch::worker_target_dir(&successor), own_target);
    assert_eq!(crate::factory_scratch::worker_target_dir(&predecessor), target);
    assert!(target.is_dir(), "refused predecessor remains intact");
    assert_eq!(fs::read(&record_path).unwrap(), dead_record, "predecessor provenance is unchanged");
    let notices = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
    let notices: Vec<_> = notices.iter()
        .filter(|notice| notice.source.starts_with("lifecycle-wake:cargo-target-handoff:"))
        .collect();
    assert_eq!(notices.len(), 1, "one supervisor alert across repeated starts");
    assert_eq!(notices[0].target, "supervisor");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn admission_gc(root: &Path, policy: TargetCachePolicy) -> TargetCacheReport {
    reclaim_scratch_for_admission(root, policy, |_, policy| {
        Ok(FilesystemCapacity {
            total_bytes: 100 << 30,
            available_bytes: 1 << 30,
            used_percent: 99,
            high_watermark_percent: policy.high_watermark_percent,
            low_watermark_percent: policy.low_watermark_percent,
            pressure: true,
        })
    })
    .unwrap()
}

/// A closed task's dead worker, still holding its build slot and checkout.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn finished_worker_slot() -> (
    crate::test_env_guard::TestEnvGuard,
    tempfile::TempDir,
    PathBuf,
    PathBuf,
    cas_types::Agent,
    cas_types::Task,
) {
    use cas_types::{Agent, AgentRole, AgentStatus, Task, TaskStatus};

    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, root, worker, _) = fixture();
    let root = root.canonicalize().unwrap();
    let worker = worker.canonicalize().unwrap();
    let artifacts_base = temp.path().join("artifacts");
    fs::write(
        root.join("config.toml"),
        format!("[factory]\nartifacts_root = {artifacts_base:?}\ntarget_cache_min_idle_secs = 60\n"),
    ).unwrap();
    let task_id = "cas-fixture";
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = Task::new(task_id.into(), "Finished work".into());
    task.status = TaskStatus::Closed;
    tasks.add(&task).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut retired = Agent::new_with_role("retired-id".into(), "retired".into(), AgentRole::Worker);
    retired.status = AgentStatus::Shutdown;
    retired.pid = Some(i32::MAX as u32);
    retired.pid_starttime = Some(1);
    retired.metadata.insert("clone_path".into(), worker.to_str().unwrap().into());
    agents.register(&retired).unwrap();
    owner::assign_slot(&root, &worker, Some(task_id)).unwrap();
    let target = crate::factory_scratch::worker_target_dir(&worker);
    let output = target.join("debug/deps/libwarm.rmeta");
    fs::create_dir_all(output.parent().unwrap()).unwrap();
    fs::write(target.join("debug/.cargo-lock"), b"").unwrap();
    fs::write(&output, b"regenerable").unwrap();
    fs::write(target.join("selected.log"), b"worker evidence").unwrap();
    (env, temp, root, worker, retired, task)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn slot_released(root: &Path, target: &Path) -> bool {
    let record = root.join("worker-target-owners").join(format!("{}.json", owner::slot_key(target).unwrap()));
    serde_json::from_slice::<serde_json::Value>(&fs::read(record).unwrap()).unwrap()["released"].as_bool().unwrap()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn age(target: &Path) {
    let old = filetime::FileTime::from_system_time(std::time::SystemTime::now() - std::time::Duration::from_secs(7200));
    for entry in WalkDir::new(target).contents_first(true) {
        filetime::set_file_mtime(entry.unwrap().path(), old).unwrap();
    }
}

/// Shutdown's one release attempt can be refused. The scheduled sweep then
/// releases the slot, with no disk pressure and the checkout kept.
#[cfg(target_os = "linux")]
#[test]
fn sweep_releases_a_slot_shutdown_could_not_cas_9d54() {
    let (_env, _temp, root, worker, retired, _task) = finished_worker_slot();
    let target = crate::factory_scratch::worker_target_dir(&worker);
    let holder = fs::File::open(target.join("debug/deps/libwarm.rmeta")).unwrap();
    crate::ui::factory::FactoryApp::stage_dead_worker_cleanup(&root, std::slice::from_ref(&retired)).unwrap();
    let mut app = crate::ui::factory::FactoryApp::for_test_at(root.clone());
    app.resume_deferred_worker_cleanups();
    app.join_worker_worktree_cleanups();
    assert!(!slot_released(&root, &target), "live output refuses the shutdown release");

    let kept = |reason: &str| {
        let report = reclaim_idle(&root).unwrap();
        assert!(!slot_released(&root, &target), "{reason}");
        let cache = report.caches.iter().find(|cache| cache.path == target).unwrap();
        assert!(cache.reason.contains(reason), "{reason}: {}", cache.reason);
    };
    kept(&format!("pid {}", std::process::id()));
    drop(holder);

    let agents = crate::store::open_agent_store(&root).unwrap();
    let mut live = retired.clone();
    live.status = cas_types::AgentStatus::Active;
    live.pid = Some(std::process::id());
    live.pid_starttime = cas_runtime::process_liveness::read_pid_starttime(std::process::id());
    agents.update(&live).unwrap();
    kept("worker is live");
    agents.update(&retired).unwrap();

    fs::write(worker.join("unsaved"), "work").unwrap();
    kept("uncommitted");
    git(&worker, &["add", "unsaved"]);
    git(&worker, &["commit", "-qm", "unpushed work"]);
    kept("unpushed");
    git(root.parent().unwrap(), &["merge", "-q", "factory/retired"]);

    reclaim_idle(&root).unwrap();
    assert!(slot_released(&root, &target));
    age(&target);
    let policy = TargetCachePolicy {
        high_watermark_percent: 85, low_watermark_percent: 75, min_idle_secs: 60, retention_count: 0,
    };
    assert!(admission_gc(&root, policy).reclaimed_bytes > 0);
    assert!(!target.exists() && worker.join("source").exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn retired_abandoned_slot() -> (
    crate::test_env_guard::TestEnvGuard,
    tempfile::TempDir,
    PathBuf,
    PathBuf,
    cas_types::Task,
    TargetCachePolicy,
) {
    use cas_types::{AgentStatus, TaskStatus};

    let (env, temp, root, worker, retired, mut task) = finished_worker_slot();
    let task_id = "cas-fixture";
    let artifacts_base = temp.path().join("artifacts");
    let tasks = crate::store::open_task_store(&root).unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let target = crate::factory_scratch::worker_target_dir(&worker);
    let output = target.join("debug/deps/libwarm.rmeta");
    let evidence = target.join("selected.log");
    let owners = root.join("worker-target-owners");
    let slot = owner::slot_key(&target).unwrap();
    let record_path = owners.join(format!("{slot}.json"));
    let assigned = fs::read(&record_path).unwrap();

    let policy = TargetCachePolicy {
        high_watermark_percent: 85,
        low_watermark_percent: 75,
        min_idle_secs: 60,
        retention_count: 1,
    };
    let released = || slot_released(&root, &target);
    let kept = |guard: &str| {
        admission_gc(&root, policy);
        assert!(!released(), "{guard}: slot stays assigned");
        assert_eq!(fs::read(&evidence).unwrap(), b"worker evidence", "{guard}");
        assert_eq!(fs::read(&output).unwrap(), b"regenerable", "{guard}");
    };

    git(root.parent().unwrap(), &["worktree", "remove", "--force", worker.to_str().unwrap()]);

    let mut live = retired.clone();
    live.status = AgentStatus::Active;
    live.pid = Some(std::process::id());
    live.pid_starttime = cas_runtime::process_liveness::read_pid_starttime(std::process::id());
    agents.update(&live).unwrap();
    kept("live registered owner");
    agents.update(&retired).unwrap();

    task.status = TaskStatus::InProgress;
    tasks.update(&task).unwrap();
    kept("nonterminal task");
    task.status = TaskStatus::Closed;
    tasks.update(&task).unwrap();

    let lease = fs::File::open(owners.join(format!("{slot}.lock"))).unwrap();
    lease.lock_exclusive().unwrap();
    kept("held lifetime lease");
    drop(lease);

    let generation = fs::read(target.join(owner::MARKER)).unwrap();
    fs::write(target.join(owner::MARKER), b"another-generation").unwrap();
    kept("mismatched target generation");
    fs::write(target.join(owner::MARKER), generation).unwrap();

    let mut other: serde_json::Value = serde_json::from_slice(&assigned).unwrap();
    other["task_id"] = "cas-unknown".into();
    fs::write(&record_path, serde_json::to_vec(&other).unwrap()).unwrap();
    kept("task unknown to the store");
    fs::write(&record_path, &assigned).unwrap();

    let rival = owners.join(format!("slot-{}.json", "0".repeat(32)));
    fs::copy(&record_path, &rival).unwrap();
    fs::write(&rival, serde_json::to_vec(&other).unwrap()).unwrap();
    kept("another slot assigned to the same checkout");
    fs::remove_file(&rival).unwrap();

    let report = admission_gc(&root, policy);
    let record = report.caches.iter().find(|cache| cache.path == target).unwrap();
    assert_eq!(record.disposition, CacheDisposition::Retained, "{record:?}");
    assert!(released(), "slot released");
    assert!(!evidence.exists());
    let artifacts = crate::config::project_factory_artifacts_root(&root, &artifacts_base).join(task_id);
    let preserved: Vec<_> = WalkDir::new(&artifacts).into_iter().flatten().collect();
    assert!(preserved.iter().any(|entry|
        entry.file_name() == "selected.log" && fs::read(entry.path()).unwrap() == b"worker evidence"));
    assert!(preserved.iter().any(|entry| entry.file_name() == "RETIREMENT.json"));

    admission_gc(&root, policy);
    assert_eq!(fs::read(&output).unwrap(), b"regenerable", "the quiet window still applies");
    age(&target);
    (env, temp, root, target, task, policy)
}

#[cfg(target_os = "linux")]
#[test]
fn gc_retires_then_reclaims_slot_assigned_to_deleted_checkout_cas_a0a4() {
    let (_env, _temp, root, target, mut task, policy) = retired_abandoned_slot();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let output = target.join("debug/deps/libwarm.rmeta");
    let record_path = root.join("worker-target-owners")
        .join(format!("{}.json", owner::slot_key(&target).unwrap()));
    let released = fs::read(&record_path).unwrap();

    task.status = cas_types::TaskStatus::InProgress;
    tasks.update(&task).unwrap();
    admission_gc(&root, policy);
    assert_eq!(fs::read(&output).unwrap(), b"regenerable", "a task reopened after retirement keeps the output");
    task.status = cas_types::TaskStatus::Closed;
    tasks.update(&task).unwrap();

    for (guard, task_id) in [("a task unknown to the store", Some("cas-unknown")), ("a slot with no task", None)] {
        let mut record: serde_json::Value = serde_json::from_slice(&released).unwrap();
        match task_id {
            Some(id) => record["task_id"] = id.into(),
            None => { record.as_object_mut().unwrap().remove("task_id"); }
        }
        fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        let report = admission_gc(&root, policy);
        let kept = report.caches.iter().find(|cache| cache.path == target).unwrap();
        assert_eq!(kept.disposition, CacheDisposition::Indeterminate, "{guard}: {kept:?}");
        assert_eq!(fs::read(&output).unwrap(), b"regenerable", "{guard} keeps the output");
    }
    fs::write(&record_path, &released).unwrap();

    let report = admission_gc(&root, policy);
    assert!(!target.exists(), "abandoned output reclaimed: {:?}", report.caches);
    assert!(report.reclaimed_bytes >= b"regenerable".len() as u64);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn named_reclaim_takes_retired_slot_of_deleted_checkout_cas_a0a4() {
    let (_env, _temp, root, target, mut task, policy) = retired_abandoned_slot();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let named = || {
        #[cfg(target_os = "linux")]
        {
            let mut report = inspect_named(&root, policy, &target, &[], false).unwrap();
            cleanup_selected_with_opt_in(&root, &mut report, policy, &[], Some(&target)).unwrap();
            report
        }
        #[cfg(target_os = "macos")]
        {
            let _ = policy;
            deep_reclaim_target(&root, &target).unwrap()
        }
    };

    task.status = cas_types::TaskStatus::InProgress;
    tasks.update(&task).unwrap();
    named();
    assert_eq!(
        fs::read(target.join("debug/deps/libwarm.rmeta")).unwrap(),
        b"regenerable",
        "a reopened task keeps the output"
    );
    task.status = cas_types::TaskStatus::Closed;
    tasks.update(&task).unwrap();

    let report = named();
    assert!(!target.exists(), "retired output reclaimed by name: {:?}", report.caches);
}

/// GitHub #3019: at 87% used, project A (93%) keeps its retired slot warm while
/// project B (85%) is refused. B's admission must clear A's slot.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn admission_reclaims_retired_slot_of_project_with_higher_watermark_cas_5d897194() {
    use cas_store::KnownRepoStore;
    #[cfg(target_os = "macos")]
    let _idle = LiveSlotsFixture::set(Some(Default::default()));
    let (_env, temp, root, target, mut task, _) = retired_abandoned_slot();
    let root_b = crate::store::init_cas_dir(&temp.path().canonicalize().unwrap().join("project-b")).unwrap();
    for (cas, high) in [(&root, 93), (&root_b, 85)] {
        fs::write(cas.join("config.toml"), format!(
            "[factory]\nartifacts_root = {:?}\ntarget_cache_high_watermark_percent = {high}\ntarget_cache_min_idle_secs = 60\n",
            temp.path().join("artifacts"),
        )).unwrap();
    }
    crate::store::known_repos::ensure_host_schema().unwrap();
    let registry = crate::store::known_repos::open_host_known_repo_store().unwrap();
    for cas in [&root, &root_b] { registry.upsert(cas.parent().unwrap()).unwrap(); }

    let gib = 1_u64 << 30;
    let disk = |path: &Path, policy| capacity_status_with(path, policy, |_| {
        let available = if target.exists() { 120 } else { 260 } * gib;
        Ok(crate::fs_space::FsSpace { total_bytes: 926 * gib, available_bytes: available, free_bytes: available })
    });
    let config = |cas: &Path| crate::config::Config::load(cas).unwrap().factory();
    let admit = || {
        let _ = fs::remove_file(root_b.join("build-guard-admission-gc.json"));
        crate::factory_build_guard::evaluate(32, Some(0.0), 0, 1, 4)
            .with_disk_probe(&root_b, &config(&root_b), None, disk)
    };

    let report = reclaim_scratch_for_admission(&root, TargetCachePolicy::from(config(&root)), disk).unwrap();
    assert_eq!(report.caches[0].disposition, CacheDisposition::Retained, "below its owner's watermark: {report:?}");

    let tasks = crate::store::open_task_store(&root).unwrap();
    task.status = cas_types::TaskStatus::InProgress;
    tasks.update(&task).unwrap();
    let refusal = admit().refusal_message();
    assert!(target.exists(), "a reopened task keeps its slot");
    let named = format!("in project {} at {}", root.parent().unwrap().display(), target.display());
    assert!(refusal.contains(&named), "{refusal}");

    task.status = cas_types::TaskStatus::Closed;
    tasks.update(&task).unwrap();
    let project = root.parent().unwrap();
    let head = crate::bounded_process::Command::new("git").args(["rev-parse", "HEAD"])
        .current_dir(project).output().unwrap();
    let walk = crate::factory_review_scratch::create_candidate(
        &root, project, &task.id, String::from_utf8(head.stdout).unwrap().trim()).unwrap();
    let review = walk.path.join("target/debug/output");
    fs::create_dir_all(review.parent().unwrap()).unwrap();
    fs::write(&review, b"review output").unwrap();
    drop(walk);
    #[cfg(target_os = "macos")]
    for (verdict, why) in [(None, "incomplete evidence"), (Some([target.clone()].into()), "a live user")] {
        let _busy = LiveSlotsFixture::set(verdict);
        admit();
        assert!(target.exists(), "{why} keeps the slot");
    }
    let admitted = admit();
    assert!(!target.exists(), "{}", admitted.refusal_message());
    assert!(admitted.violations().is_empty(), "{:?}", admitted.violations());
    assert!(review.exists(), "project A's review scratch is not B's to clear");
    assert!(crate::factory_review_scratch::reclaim_targets(&root, None) > 0, "its owner can still clear it");
}
