//! `factory_target_cache` through the `cas` application: worker retirement and
//! slot handoff, the MCP named-reclaim routes and deep reclaim. Each reaches the
//! application's process-group registry, shutdown safety or MCP service.
#![cfg(unix)]

use crate::factory_target_cache::*;
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[cfg(unix)]
mod retirement {
    use super::*;
    use crate::factory_target_cache::retirement::*;
    use fs2::FileExt;
    use std::io;

    fn git(repo: &Path, args: &[&str]) {
        let output = crate::bounded_process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("git must be available for worktree discovery coverage");
        assert!(
            output.status.success(),
            "git command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "fixture@example.invalid"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        fs::write(repo.join("source"), "keep").unwrap();
        fs::write(repo.join(".gitignore"), "/target/\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "fixture"]);
        let root = repo.join(".cas");
        let worker = root.join("worktrees/retired");
        fs::create_dir_all(worker.parent().unwrap()).unwrap();
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-qb",
                "factory/retired",
                worker.to_str().unwrap(),
            ],
        );
        drop(
            owner::acquire(&root, &worker)
                .unwrap()
                .unwrap(),
        );
        fs::create_dir_all(worker.join("target/debug/deps")).unwrap();
        fs::write(worker.join("target/debug/.cargo-lock"), "").unwrap();
        fs::write(worker.join("target/debug/deps/output"), "regenerable").unwrap();
        fs::write(worker.join("target/worker-check.log"), "proof log").unwrap();
        fs::create_dir_all(worker.join("target/nextest")).unwrap();
        fs::write(worker.join("target/nextest/junit.xml"), "proof receipt").unwrap();
        let artifacts = temp.path().join("artifacts/cas-fixture");
        (temp, root, worker, artifacts)
    }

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

    #[test]
    fn reused_checkout_path_replaces_slot_whose_target_was_deleted_cas_a0a4() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (_temp, root, worker, _) = fixture();
        let root = root.canonicalize().unwrap();
        let worker = worker.canonicalize().unwrap();
        owner::assign_slot(&root, &worker, Some("cas-old")).unwrap();
        let deleted = crate::factory_scratch::worker_target_dir(&worker);
        fs::remove_dir_all(&deleted).unwrap();
        let path = worker.to_str().unwrap();
        git(root.parent().unwrap(), &["worktree", "remove", "--force", path]);
        git(root.parent().unwrap(), &["worktree", "add", "-q", path, "factory/retired"]);

        let lock_path = root.join("worker-target-owners")
            .join(format!("{}.lock", owner::slot_key(&deleted).unwrap()));
        let lease = fs::File::open(&lock_path).unwrap();
        lease.lock_exclusive().unwrap();
        let held = owner::assign_slot(&root, &worker, Some("cas-new")).unwrap_err();
        assert_eq!(held.kind(), io::ErrorKind::WouldBlock, "{held}");
        assert_eq!(crate::factory_scratch::worker_target_dir(&worker), deleted, "a held lease keeps the assignment");

        let aside = lock_path.with_extension("aside");
        fs::rename(&lock_path, &aside).unwrap();
        fs::write(&lock_path, b"").unwrap();
        owner::assign_slot(&root, &worker, Some("cas-new")).unwrap_err();
        assert_eq!(crate::factory_scratch::worker_target_dir(&worker), deleted, "a replaced lease keeps the assignment");
        fs::rename(&aside, &lock_path).unwrap();
        drop(lease);

        owner::assign_slot(&root, &worker, Some("cas-new")).unwrap();
        let target = crate::factory_scratch::worker_target_dir(&worker);
        assert_ne!(target, deleted);
        assert!(target.join(owner::MARKER).is_file());
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod named {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn service(core: crate::mcp::CasCore) -> crate::mcp::CasService {
        #[cfg(feature = "mcp-proxy")]
        let service = crate::mcp::CasService::new(core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let service = crate::mcp::CasService::new(core);
        service
    }

    fn fixture() -> (
        crate::test_env_guard::TestEnvGuard,
        PathBuf,
        PathBuf,
        cas_types::Task,
        TargetCachePolicy,
    ) {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let repo = env.home().canonicalize().unwrap().join("repo");
        let cas = crate::store::init_cas_dir(&repo).unwrap();
        let scratch = env.home().canonicalize().unwrap().join("scratch");
        fs::write(
            cas.join("config.toml"),
            format!("[factory]\nscratch_root = {:?}\n", scratch),
        )
        .unwrap();
        let worker = cas.join("worktrees/retired");
        fs::create_dir_all(&worker).unwrap();
        fs::write(worker.join("source.rs"), b"keep source").unwrap();
        drop(owner::acquire(&cas, &worker).unwrap().unwrap());
        let target = crate::factory_scratch::worker_target_dir(&worker);
        fs::create_dir_all(target.join("debug")).unwrap();
        fs::write(target.join("debug/output"), b"regenerable").unwrap();
        fs::write(target.join("debug/.cargo-lock"), b"").unwrap();
        let mut agent = cas_types::Agent::new("retired-owner".into(), "retired".into());
        agent.pid = Some(i32::MAX as u32);
        cas_runtime::process_liveness::stamp_pid_fingerprint(&mut agent, i32::MAX as u32);
        agent.pid_starttime = Some(1);
        agent.status = cas_types::AgentStatus::Shutdown;
        agent
            .metadata
            .insert("clone_path".into(), worker.display().to_string());
        crate::store::open_agent_store(&cas)
            .unwrap()
            .register(&agent)
            .unwrap();
        let mut task = cas_types::Task::new("cas-done".into(), "finished work".into());
        task.assignee = Some(agent.id);
        task.status = cas_types::TaskStatus::Closed;
        crate::store::open_task_store(&cas)
            .unwrap()
            .add(&task)
            .unwrap();
        let old =
            filetime::FileTime::from_system_time(SystemTime::now() - Duration::from_secs(7200));
        for entry in WalkDir::new(&target).contents_first(true) {
            filetime::set_file_mtime(entry.unwrap().path(), old).unwrap();
        }
        let unrelated = worker.join("target");
        fs::create_dir_all(&unrelated).unwrap();
        fs::write(unrelated.join("proof.txt"), b"keep proof").unwrap();
        let policy = TargetCachePolicy {
            high_watermark_percent: 100,
            low_watermark_percent: 99,
            min_idle_secs: 60,
            retention_count: 1,
        };
        (env, cas, target, task, policy)
    }

    #[tokio::test]
    async fn named_consent_mcp_route_is_narrow_and_dry_by_default() {
        use rmcp::handler::server::wrapper::Parameters;
        #[cfg(target_os = "macos")]
        if run_test_in_lsof_denied_child() {
            return;
        }

        let (_env, cas, target, _task, _policy) = fixture();
        // The real request handler loads policy, rather than the unit test policy.
        let config = fs::read_to_string(cas.join("config.toml")).unwrap();
        fs::write(
            cas.join("config.toml"),
            format!("{config}target_cache_min_idle_secs = 60\n"),
        )
        .unwrap();
        let supervisor = cas_types::Agent::new_with_role(
            "supervisor".into(),
            "supervisor".into(),
            cas_types::AgentRole::Supervisor,
        );
        let agents = crate::store::open_agent_store(&cas).unwrap();
        agents.register(&supervisor).unwrap();
        let core = crate::mcp::CasCore::with_daemon(cas.clone(), None, None);
        core.set_agent_id_for_testing(supervisor.id.clone());
        let service = service(core);
        let request = |force, dry_run| {
            serde_json::json!({"action":"gc_cleanup", "full":true,
            "reclaim_unknown_target": target, "force":force, "dry_run":dry_run})
        };
        for (force, dry_run) in [(true, None), (false, Some(false))] {
            let result = service
                .factory_request(Parameters(
                    serde_json::from_value(request(force, dry_run)).unwrap(),
                ))
                .await
                .unwrap();
            assert_ne!(result.is_error, Some(true), "{result:?}");
            assert!(
                target.join("debug/output").is_file(),
                "incomplete consent reclaimed cache"
            );
        }
        let mut incompatible = request(true, Some(false));
        incompatible["artifacts"] = true.into();
        assert!(
            service
                .factory_request(Parameters(serde_json::from_value(incompatible).unwrap()))
                .await
                .is_err()
        );
        assert!(target.exists());
        let result = service
            .factory_request(Parameters(
                serde_json::from_value(request(true, Some(false))).unwrap(),
            ))
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        #[cfg(target_os = "macos")]
        {
            let report = target_cache_status(&result);
            assert_eq!(report["dry_run"], true);
            assert_eq!(report["reclaimed_bytes"], 0);
            assert!(target.join("debug/output").is_file());
            assert_eq!(report["terminal_reclaim_command"].as_str(), Some(TERMINAL_RECLAIM_COMMAND));
            let mut default_view = request(true, Some(false));
            default_view.as_object_mut().unwrap().remove("full");
            let result = service
                .factory_request(Parameters(serde_json::from_value(default_view).unwrap()))
                .await
                .unwrap();
            let text = result
                .content
                .iter()
                .filter_map(|content| match content {
                    rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect::<String>();
            assert!(text.contains(TERMINAL_RECLAIM_COMMAND), "default view dropped the terminal handoff: {text}");
            assert!(target.join("debug/output").is_file());
        }
        #[cfg(not(target_os = "macos"))]
        assert!(!target.exists(), "native MCP named reclaim failed: {result:?}");
        assert!(cas.join("worktrees/retired/source.rs").is_file());
        assert!(cas.join("worktrees/retired/target/proof.txt").is_file());
        assert!(
            agents.get("retired-owner").is_ok(),
            "named route entered unrelated stale-agent GC"
        );
    }

    #[cfg(target_os = "linux")]
    async fn legacy_mcp_request(
        service: &crate::mcp::CasService,
        target: &Path,
        dry_run: bool,
    ) -> serde_json::Value {
        use rmcp::handler::server::wrapper::Parameters;
        let request = serde_json::from_value(serde_json::json!({"action":"gc_cleanup", "full":true,
            "reclaim_unknown_target":target, "force":true, "dry_run":dry_run}))
        .unwrap();
        let result = service.factory_request(Parameters(request)).await.unwrap();
        assert_ne!(result.is_error, Some(true), "{result:?}");
        target_cache_status(&result)
    }

    fn target_cache_status(result: &rmcp::model::CallToolResult) -> serde_json::Value {
        let text = result
            .content
            .iter()
            .filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        serde_json::from_str(
            text.lines()
                .find_map(|line| line.strip_prefix("TARGET_CACHE_STATUS_JSON="))
                .expect(&text),
        )
        .unwrap()
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn legacy_exact_mcp_routes_preserve_scope_and_destructive_guards() {
        let (_env, cas, unrelated, _task, _policy) = fixture();
        let proc_root = cas.parent().unwrap().join("proc-fixture");
        let process = proc_root.join("123");
        fs::create_dir_all(process.join("fd")).unwrap();
        fs::write(process.join("stat"), "123 (fixture process) S 0 0 0 0 0 0").unwrap();
        std::os::unix::fs::symlink("/unrelated", process.join("cwd")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/program", process.join("exe")).unwrap();
        fs::write(process.join("cmdline"), b"program\0").unwrap();
        fs::write(process.join("maps"), b"").unwrap();
        let _process_fixture = ProcessFixture::new(&cas, &proc_root);
        let config = format!(
            "{}target_cache_min_idle_secs = 60\n",
            fs::read_to_string(cas.join("config.toml")).unwrap()
        );
        fs::write(cas.join("config.toml"), &config).unwrap();
        let core = crate::mcp::CasCore::with_daemon(cas.clone(), None, None);
        core.set_agent_id_for_testing("supervisor".into());
        let supervisor = cas_types::Agent::new_with_role(
            "supervisor".into(),
            "supervisor".into(),
            cas_types::AgentRole::Supervisor,
        );
        crate::store::open_agent_store(&cas)
            .unwrap()
            .register(&supervisor)
            .unwrap();
        let service = service(core);
        let checkout = cas.join("epic-missing-gitdir");
        fs::create_dir_all(&checkout).unwrap();
        fs::write(
            checkout.join(".git"),
            "gitdir: /nonexistent-eaf7/git-admin\n",
        )
        .unwrap();
        let worker_checkout = cas.join("worktrees/missing-gitdir");
        fs::create_dir_all(&worker_checkout).unwrap();
        fs::write(
            worker_checkout.join(".git"),
            "gitdir: /nonexistent-eaf7/worker-admin\n",
        )
        .unwrap();
        let targets = [
            checkout.join("target"),
            cas.join("merge-sweeps/assembly-target"),
            worker_checkout.join("target"),
        ];
        let old =
            filetime::FileTime::from_system_time(SystemTime::now() - Duration::from_secs(7200));
        let age = |target: &Path| {
            for entry in WalkDir::new(target).contents_first(true) {
                filetime::set_file_mtime(entry.unwrap().path(), old).unwrap();
            }
        };
        for target in &targets {
            fs::create_dir_all(target.join("debug")).unwrap();
            fs::write(target.join("debug/output"), b"regenerable").unwrap();
            fs::write(target.join("debug/.cargo-lock"), b"").unwrap();
            fs::write(target.parent().unwrap().join("source.rs"), b"keep WIP").unwrap();
            age(target);
        }
        let proof = cas.join("artifacts/cas-proof/LEDGER.md");
        fs::create_dir_all(proof.parent().unwrap()).unwrap();
        fs::write(&proof, b"durable proof").unwrap();
        for target in &targets {
            let named = inspect_named(&cas, _policy, target, &[], true).unwrap();
            assert_eq!(named.caches.len(), 1);
            assert_eq!(named.caches[0].ownership(), CacheOwnership::Unknown);
            let preview = legacy_mcp_request(&service, target, true).await;
            assert_eq!(
                preview["caches"].as_array().unwrap().len(),
                1,
                "named route scanned unrelated caches: {preview}"
            );
            assert_eq!(
                preview["caches"][0]["path"],
                serde_json::to_value(target).unwrap()
            );
            assert_eq!(preview["reclaimed_bytes"], 0);
            let parent = legacy_mcp_request(&service, target.parent().unwrap(), false).await;
            assert_eq!(parent["reclaimed_bytes"], 0);
            let alias = target.with_file_name("alias-target");
            std::os::unix::fs::symlink(target, &alias).unwrap();
            let alias_report = legacy_mcp_request(&service, &alias, false).await;
            assert_eq!(alias_report["reclaimed_bytes"], 0);
            let output = target.join("debug/output");
            let handle = fs::File::open(&output).unwrap();
            std::os::unix::fs::symlink(&output, process.join("fd/3")).unwrap();
            let live = legacy_mcp_request(&service, target, false).await;
            assert_eq!(live["reclaimed_bytes"], 0);
            assert_eq!(live["caches"][0]["disposition"], "live_process", "{live}");
            drop(handle);
            fs::remove_file(process.join("fd/3")).unwrap();
            fs::remove_file(process.join("maps")).unwrap();
            fs::create_dir(process.join("maps")).unwrap();
            let opaque = legacy_mcp_request(&service, target, false).await;
            assert_eq!(opaque["reclaimed_bytes"], 0);
            assert_eq!(
                opaque["caches"][0]["disposition"], "indeterminate",
                "{opaque}"
            );
            fs::remove_dir(process.join("maps")).unwrap();
            fs::write(process.join("maps"), b"").unwrap();
            fs::write(&output, b"regenerable").unwrap();
            let recent = legacy_mcp_request(&service, target, false).await;
            assert_eq!(recent["reclaimed_bytes"], 0);
            assert_eq!(
                recent["caches"][0]["disposition"], "recent_write",
                "{recent}"
            );
            age(target);
            fs::write(target.join("LEDGER.md"), b"embedded proof").unwrap();
            age(target);
            let evidence = legacy_mcp_request(&service, target, false).await;
            assert_eq!(evidence["reclaimed_bytes"], 0);
            assert_eq!(
                fs::read(target.join("LEDGER.md")).unwrap(),
                b"embedded proof"
            );
            fs::remove_file(target.join("LEDGER.md")).unwrap();
            age(target);
            let dangling = target.parent().unwrap().join("dangling-evidence");
            std::os::unix::fs::symlink(target.join("absent-evidence"), &dangling).unwrap();
            fs::write(
                cas.join("config.toml"),
                format!("{config}artifacts_root = {:?}\n", dangling),
            )
            .unwrap();
            let indeterminate = legacy_mcp_request(&service, target, false).await;
            assert_eq!(indeterminate["reclaimed_bytes"], 0);
            assert_eq!(
                indeterminate["caches"][0]["disposition"], "indeterminate",
                "{indeterminate}"
            );
            fs::write(cas.join("config.toml"), &config).unwrap();
            assert_eq!(fs::read(&output).unwrap(), b"regenerable");
            let reclaimed = legacy_mcp_request(&service, target, false).await;
            assert!(!target.exists(), "legacy exact reclaim failed: {reclaimed}");
            assert_eq!(reclaimed["caches"].as_array().unwrap().len(), 1);
            assert_eq!(reclaimed["caches"][0]["disposition"], "reclaimed");
            assert_eq!(
                fs::read(target.parent().unwrap().join("source.rs")).unwrap(),
                b"keep WIP"
            );
            assert_eq!(fs::read(&proof).unwrap(), b"durable proof");
            assert!(unrelated.join("debug/output").is_file());
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unknown_target {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn policy() -> TargetCachePolicy {
        TargetCachePolicy {
            high_watermark_percent: 80,
            low_watermark_percent: 60,
            min_idle_secs: 60,
            retention_count: 1,
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn unknown_cache_fixture() -> (
        tempfile::TempDir,
        PathBuf,
        PathBuf,
        PathBuf,
        TargetCachePolicy,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cas = crate::store::init_cas_dir(&root).unwrap();
        let checkout = cas.join("epic-missing-gitdir");
        let target = checkout.join("target");
        fs::create_dir_all(target.join("debug")).unwrap();
        fs::write(
            checkout.join(".git"),
            "gitdir: /nonexistent-cas-49b9/git-admin\n",
        )
        .unwrap();
        fs::write(checkout.join("source.rs"), b"uncommitted WIP").unwrap();
        fs::write(target.join("debug/output.rlib"), b"regenerable").unwrap();
        fs::write(target.join("debug/.cargo-lock"), b"").unwrap();
        fs::create_dir_all(cas.join("artifacts/cas-proof")).unwrap();
        fs::write(
            cas.join("artifacts/cas-proof/LEDGER.md"),
            b"durable evidence",
        )
        .unwrap();
        let retired = cas.join("merge-sweeps/assembly-target");
        fs::create_dir_all(&retired).unwrap();
        fs::write(retired.join("output.rlib"), b"scratch").unwrap();
        fs::write(
            retired.parent().unwrap().join("source.rs"),
            b"keep assembly source",
        )
        .unwrap();
        let old = SystemTime::now() - Duration::from_secs(4 * 3600);
        for cache in [&target, &retired] {
            for entry in WalkDir::new(cache).contents_first(true) {
                let path = entry.unwrap().into_path();
                fs::File::open(path)
                    .unwrap()
                    .set_times(fs::FileTimes::new().set_modified(old))
                    .unwrap();
            }
        }
        let proc = root.join("proc");
        #[cfg(target_os = "linux")]
        fs::create_dir_all(&proc).unwrap();
        let policy = TargetCachePolicy {
            min_idle_secs: 2 * 3600,
            retention_count: 0,
            ..policy()
        };
        (temp, cas, target, proc, policy)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn cas_49b9_exact_unknown_target_opt_in_reclaims_only_quiet_regenerable_subtree() {
        #[cfg(target_os = "macos")]
        let _trace = tracing::subscriber::set_default(
            tracing_subscriber::fmt().with_max_level(tracing::Level::DEBUG).finish(),
        );
        let (_temp, cas, target, _proc, policy) = unknown_cache_fixture();
        let retired = cas.join("merge-sweeps/assembly-target");
        for (cache, expected_bytes) in [(&target, 11), (&retired, 7)] {
            let report = inspect(&cas, policy, &[], &[], false).unwrap();
            let row = report.caches.iter().find(|row| &row.path == cache).unwrap();
            assert_eq!(row.disposition, CacheDisposition::OwnershipUncertain);
            #[cfg(target_os = "linux")]
            let report = {
                let mut report = report;
                cleanup_with_proc_for_tests(&cas, &mut report, policy, Some(cache), &_proc).unwrap();
                report
            };
            #[cfg(target_os = "macos")]
            let report = deep_reclaim_target(&cas, cache).unwrap();
            let row = report.caches.iter().find(|row| &row.path == cache).unwrap();
            assert!(
                !cache.exists(),
                "exact opt-in plus proven quietness must reclaim {}: {:?} {}",
                cache.display(),
                row.disposition,
                row.reason
            );
            assert_eq!(row.disposition, CacheDisposition::Reclaimed);
            assert_eq!(report.reclaimed_bytes, expected_bytes);
            assert_eq!(
                report
                    .caches
                    .iter()
                    .filter(|row| row.disposition == CacheDisposition::Reclaimed)
                    .count(),
                1
            );
            if cache == &target {
                assert_eq!(
                    fs::read(retired.join("output.rlib")).unwrap(),
                    b"scratch",
                    "consent names only one cache"
                );
            }
        }
        assert_eq!(
            fs::read(retired.parent().unwrap().join("source.rs")).unwrap(),
            b"keep assembly source"
        );
        assert_eq!(
            fs::read(target.parent().unwrap().join("source.rs")).unwrap(),
            b"uncommitted WIP"
        );
        assert_eq!(
            fs::read(cas.join("artifacts/cas-proof/LEDGER.md")).unwrap(),
            b"durable evidence"
        );
    }
}
