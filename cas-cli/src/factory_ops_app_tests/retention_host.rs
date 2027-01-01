//! Host artifact retention tests, moved from
//! `cas_factory_ops::artifacts::retention::host`: a sweep reads review
//! scratch through the application host.

use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use cas_store::{AgentStore, KnownRepoStore, TaskStore};
use chrono::Utc;

use crate::artifacts::retention::host::{reclaimable_by_size, sweep};
use crate::bounded_process::Command;

const BUDGET: Duration = Duration::from_secs(20);

fn git(path: &Path, args: &[&str]) {
    let output = Command::new("git").arg("-C").arg(path).args(args)
        .env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env_remove("GIT_INDEX_FILE").env_remove("GIT_COMMON_DIR")
        .output().unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn host_retention_reclaims_with_pre_dispatch_schema() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let legacy_project = env.home().join("a-legacy");
    let healthy_project = env.home().join("z-healthy");
    let legacy = crate::store::init_cas_dir(&legacy_project).unwrap();
    let healthy = crate::store::init_cas_dir(&healthy_project).unwrap();
    for (root, name) in [(&legacy, "legacy"), (&healthy, "healthy")] {
        fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = {name:?}\n")).unwrap();
    }
    crate::store::known_repos::register_repo_strict(&legacy_project).unwrap();
    crate::store::known_repos::register_repo_strict(&healthy_project).unwrap();

    let cited = healthy.join("scratch/cited");
    let expired = healthy.join("scratch/expired");
    let payload = b"scratch data";
    let old = SystemTime::now() - Duration::from_secs(2 * 86400);
    for path in [&cited, &expired] {
        fs::create_dir_all(path).unwrap();
        let inventory = path.join("inventory");
        fs::write(&inventory, payload).unwrap();
        for aged in [inventory.as_path(), path.as_path()] {
            File::open(aged).unwrap().set_times(fs::FileTimes::new().set_modified(old)).unwrap();
        }
    }
    let mut task = cas_types::Task::new("cas-legacy-live".into(), "Legacy live task".into());
    task.notes = cited.to_string_lossy().into_owned();
    cas_store::SqliteTaskStore::open(&legacy)
        .unwrap()
        .add(&task)
        .unwrap();
    let db = cas_store::shared_db::shared_connection(&legacy.join("cas.db")).unwrap();
    db.lock()
        .unwrap()
        .execute_batch("ALTER TABLE tasks DROP COLUMN review_dispatch_id")
        .unwrap();

    let report = sweep(&healthy, true).unwrap();
    assert!(!report.incomplete && report.errors.is_empty(), "{report:?}");
    assert_eq!(report.reclaimed_bytes(), payload.len() as u64, "{report:?}");
    assert!(!expired.exists());
    assert_eq!(fs::read(cited.join("inventory")).unwrap(), payload);
    assert!(!cas_store::shared_db::column_exists(
        &db.lock().unwrap(),
        "tasks",
        "review_dispatch_id"
    ));
}

#[test]
fn host_retention_skips_a_missing_store_but_stops_on_an_unreadable_one() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let register = |name: &str| {
        let project = env.home().join(name);
        let root = crate::store::init_cas_dir(&project).unwrap();
        fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = {name:?}\n")).unwrap();
        crate::store::known_repos::register_repo_strict(&project).unwrap();
        (project, root)
    };
    let (gone, _) = register("a-gone");
    let (broken, broken_root) = register("m-broken");
    let (_, healthy) = register("z-healthy");
    let payload = b"scratch data";
    let old = SystemTime::now() - Duration::from_secs(2 * 86400);
    let expired = |name: &str| {
        let path = healthy.join("scratch").join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("inventory"), payload).unwrap();
        for aged in [path.join("inventory"), path.clone()] {
            File::open(aged).unwrap().set_times(fs::FileTimes::new().set_modified(old)).unwrap();
        }
        path
    };

    fs::remove_dir_all(&gone).unwrap();
    fs::create_dir_all(healthy.join("worktrees")).unwrap();
    fs::write(healthy.join("worktrees/.DS_Store"), b"metadata").unwrap();
    let (first, second) = (expired("first"), expired("second"));
    let reclaims = cfg!(target_os = "linux");
    assert_eq!(reclaimable_by_size(&healthy, BUDGET).len(), if reclaims { 2 } else { 0 });
    let report = sweep(&healthy, true).unwrap();
    assert!(!report.incomplete && report.errors.is_empty(), "{report:?}");
    assert!(report.missing_stores.len() == 1 && report.missing_stores[0].ends_with("a-gone/.cas"), "{report:?}");
    if reclaims {
        assert_eq!(report.reclaimed_bytes(), 2 * payload.len() as u64, "{report:?}");
        assert!(!first.exists() && !second.exists());
    } else {
        assert_eq!(report.reclaimed_bytes(), 0);
        for path in [&first, &second] {
            assert!(report.rows.iter().any(|row| &row.path == path
                && row.disposition == "retained: live or unverifiable native process"), "{report:?}");
            assert_eq!(fs::read(path.join("inventory")).unwrap(), payload);
        }
    }

    #[cfg(unix)]
    {
        let protected = env.home().join("Documents/old");
        fs::create_dir_all(&protected).unwrap();
        let alias = env.home().join("scratch-link");
        std::os::unix::fs::symlink(&protected, &alias).unwrap();
        let config = broken_root.join("config.toml");
        let original = fs::read_to_string(&config).unwrap();
        for scratch in [&alias, &protected] {
            if scratch == &protected && !cfg!(target_os = "macos") { continue; }
            fs::write(&config, format!("{original}\n[factory]\nscratch_root = {scratch:?}\n")).unwrap();
            let report = crate::artifacts::retention::host::preview(&healthy, Instant::now() + BUDGET).unwrap();
            assert!(report.incomplete && report.reclaimed_bytes() == 0, "{report:?}");
        }
        fs::write(config, original).unwrap();
        let root = broken_root.join("worktrees");
        if root.exists() { fs::remove_dir(&root).unwrap(); }
        for link in [root.clone(), root.join("worker")] {
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&protected, &link).unwrap();
            let report = crate::artifacts::retention::host::preview(&healthy, Instant::now() + BUDGET).unwrap();
            if link == root || cfg!(target_os = "macos") {
                assert!(report.incomplete && report.errors.iter().any(|e| e.contains(link.to_str().unwrap())), "{report:?}");
            } else {
                assert!(!report.incomplete && report.rows.iter().any(|row| row.path == link
                    && row.disposition.starts_with("retained: symlinked retention path")), "{report:?}");
            }
            assert_eq!(report.reclaimed_bytes(), 0);
            fs::remove_file(link).unwrap();
        }
    }

    // Negative control: a store that exists but cannot be read may cite
    // evidence, so it still fails the pass and nothing is deleted.
    fs::remove_file(broken_root.join("cas.db")).unwrap();
    let retained = expired("third");
    let report = sweep(&healthy, true).unwrap();
    assert!(report.incomplete, "{report:?}");
    assert!(report.errors.iter().any(|error| error.contains("m-broken")), "{report:?}");
    assert_eq!(report.reclaimed_bytes(), 0, "{report:?}");
    assert_eq!(fs::read(retained.join("inventory")).unwrap(), payload);
    assert!(broken.exists());
    let registered = crate::store::known_repos::open_host_known_repo_store().unwrap().list().unwrap();
    assert!(registered.iter().any(|repo| repo.path.ends_with("a-gone")), "skipping a store never deregisters it: {registered:?}");
}

#[test]
fn host_retention_replays_inventory_cas_d740() {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let gib = 1024_u64.pow(3);
    let old = SystemTime::now() - Duration::from_secs(30 * 86400);
    let sparse = |path: &Path, bytes| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = File::create(path).unwrap();
        file.set_len(bytes).unwrap();
        file.set_times(fs::FileTimes::new().set_modified(old)).unwrap();
        File::open(path.parent().unwrap()).unwrap().set_times(fs::FileTimes::new().set_modified(old)).unwrap();
    };
    let mut roots = Vec::new();
    for (name, size) in [("cassy", 40), ("gabber", 42)] {
        let project = env.home().join(name);
        let root = crate::store::init_cas_dir(&project).unwrap();
        fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = {name:?}\n")).unwrap();
        crate::store::known_repos::register_repo_strict(&project).unwrap();
        let mut task = cas_types::Task::new(format!("cas-{name}-old"), "Inventory fixture".into());
        task.status = cas_types::TaskStatus::Closed;
        task.closed_at = Some(Utc::now() - chrono::Duration::days(30));
        task.updated_at = task.closed_at.unwrap();
        cas_store::SqliteTaskStore::open(&root).unwrap().add(&task).unwrap();
        let artifacts = crate::config::project_factory_artifacts_root(&root, &crate::config::resolved_factory_artifacts_root(None));
        sparse(&artifacts.join(&task.id).join("inventory"), size * gib);
        roots.push(root);
    }
    sparse(&roots[0].join("scratch/old/inventory"), 6 * gib);
    sparse(&roots[0].join("review-scratch/old/inventory"), 32 * gib);
    // Source and target sizes are accounted separately, without hashing or
    // allocating the reported 73 GiB of ignored checkout scratch.
    let worktree = roots[0].join("worktrees/retired");
    fs::create_dir_all(&worktree).unwrap();
    let mut owner = cas_types::Agent::new("retired-fixture".into(), "retired".into());
    owner.status = cas_types::AgentStatus::Shutdown;
    owner.role = cas_types::AgentRole::Worker;
    cas_store::SqliteAgentStore::open(&roots[0]).unwrap().register(&owner).unwrap();
    git(&worktree, &["init", "-b", "factory/retired"]);
    git(&worktree, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test", "commit", "--allow-empty", "-m", "fixture"]);
    git(&worktree, &["update-ref", "refs/remotes/origin/factory/retired", "HEAD"]);
    fs::write(worktree.join(".git/info/exclude"), "inventory\ntarget/\n").unwrap();
    sparse(&worktree.join("inventory"), 73 * gib);
    sparse(&crate::factory_scratch::worker_target_dir(&worktree).join("inventory"), gib);
    let started = Instant::now();
    let report = sweep(&roots[0], false).unwrap();
    assert!(!report.incomplete, "{report:?}");
    assert!(started.elapsed() < BUDGET);
    assert_eq!(report.reclaimed_bytes(), 0);
    for (category, size) in [("artifacts", 82), ("scratch", 6), ("review-scratch", 32), ("worktrees", 73), ("targets", 1)] {
        let bytes: u64 = report.rows.iter().filter(|row| row.category == category && row.disposition == "reclaimable").map(|row| row.bytes).sum();
        assert_eq!(bytes, size * gib, "{category}: {report:?}");
    }
    assert_eq!(fs::metadata(worktree.join("inventory")).unwrap().len(), 73 * gib);
    assert!(!crate::store::known_repos::host_cas_dir().join("retention").join("last-sweep.json").exists());
    eprintln!("fixture inventory: cassy artifacts=40GiB gabber artifacts=42GiB worktrees=73GiB review-scratch=32GiB scratch=6GiB targets=1GiB; input disk=84%; preview reclaimed_bytes=0 elapsed_ms={}", started.elapsed().as_millis());
}

#[cfg(unix)]
#[test]
fn host_retention_removes_the_opencode_databases_of_agents_that_are_gone() {
    use std::os::unix::fs::PermissionsExt;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let project = env.home().join("project");
    let root = crate::store::init_cas_dir(&project).unwrap();
    let agents = cas_store::SqliteAgentStore::open(&root).unwrap();
    for (name, status) in [("live", cas_types::AgentStatus::Active), ("retired", cas_types::AgentStatus::Shutdown)] {
        let mut agent = cas_types::Agent::new(format!("{name}-id"), name.into());
        agent.role = cas_types::AgentRole::Worker;
        agent.status = status;
        agents.register(&agent).unwrap();
    }
    let hours_ago = |hours: u64| SystemTime::now() - Duration::from_secs(hours * 3600);
    let old = hours_ago(25);
    let state = |agents: &str, root: &Path, name: &str, written: SystemTime| {
        let folder = root.join(agents).join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("opencode.db"), "fake login").unwrap();
        for (path, modified) in [(folder.join("opencode.db"), written), (folder.clone(), old)] {
            File::open(path).unwrap().set_times(fs::FileTimes::new().set_modified(modified)).unwrap();
        }
        folder
    };
    let database = |root: &Path, name: &str, written: SystemTime| state("opencode/agents", root, name, written);
    let host = env.home().join(".cas");
    // The same name ran under both harnesses; only its OpenCode folder is old.
    let sibling = state("agy/agents", &root, "retired", hours_ago(1));
    let gone = [database(&root, "retired", old), database(&root, "unregistered", old), database(&host, "settings", old)];
    // A worker without a registration may still write, and the host may run a factory.
    let kept = [database(&root, "live", old), database(&root, "writing", hours_ago(23)), database(&host, "home-worker", old)];

    sweep(&root, false).unwrap();
    assert!(gone.iter().chain(&kept).all(|folder| folder.exists()), "a preview deletes nothing");
    let report = sweep(&root, true).unwrap();
    assert!(gone.iter().all(|folder| !folder.exists()), "{report:?}");
    assert!(kept.iter().all(|folder| folder.join("opencode.db").exists()), "{report:?}");
    assert!(sibling.join("opencode.db").exists(), "{report:?}");
    assert_eq!(fs::metadata(root.join("opencode/agents")).unwrap().permissions().mode() & 0o777, 0o700);
}
