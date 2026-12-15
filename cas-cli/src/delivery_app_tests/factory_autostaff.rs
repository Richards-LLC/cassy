//! `factory_autostaff` through the `cas` application: a pass spawns through
//! the host's spawner, and the morning report through its operator reply.

use std::path::PathBuf;

use cas_types::{Agent, AgentRole, Priority, Task, TaskStatus, TaskType};
use chrono::{DateTime, Local, Utc};

use crate::factory_autostaff::*;

const SESSION: &str = "autostaff-fixture";

struct Fixture {
    _env: crate::test_env_guard::TestEnvGuard,
    _project: tempfile::TempDir,
    root: PathBuf,
}

fn fixture() -> Fixture {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_FACTORY_BUILD_GUARD", "off");
    crate::store::known_repos::ensure_host_schema().unwrap();
    let project = tempfile::TempDir::new().unwrap();
    let repo = project.path().canonicalize().unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-q", "--allow-empty", "-m", "base"],
    ] {
        let status = crate::bounded_process::Command::new("git").arg("-C").arg(&repo).args(args).status().unwrap();
        assert!(status.success(), "git {args:?}");
    }
    let root = crate::store::init_cas_dir(&repo).unwrap();
    // A harness with no account probe, so the spawn body does not depend on
    // which CLIs this machine is logged in to.
    let path = root.join("config.toml");
    let mut config = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(!config.contains("[project]"), "fixture config already names a project");
    config.push_str("\n[llm.worker]\nharness = \"grok\"\n[project]\ncanonical_id = \"autostaff-fixture\"\n");
    std::fs::write(&path, config).unwrap();
    Fixture { _env: env, _project: project, root }
}

impl Fixture {
    fn policy(&self, enabled: bool, max_workers: usize) {
        let mut config = crate::config::Config::load(&self.root).unwrap();
        let factory = config.factory.get_or_insert_with(Default::default);
        factory.autostaff.enabled = enabled;
        factory.autostaff.max_workers = max_workers;
        config.save(&self.root).unwrap();
    }

    fn live_worker(&self, name: &str) {
        let mut agent = Agent::new(format!("{name}-id"), name.to_string());
        agent.role = AgentRole::Worker;
        agent.factory_session = Some(SESSION.to_string());
        agent.heartbeat();
        crate::store::open_agent_store(&self.root).unwrap().register(&agent).unwrap();
    }

    fn task(&self, id: &str, priority: i32, edit: impl FnOnce(&mut Task)) {
        let mut task = Task::new(id.to_string(), format!("Fix {id}"));
        task.task_type = TaskType::Bug;
        task.priority = Priority(priority);
        task.description = format!("Reported in https://github.com/o/r/issues/{}", id.len() + priority as usize);
        task.deliverables.work_target =
            crate::mcp::tools::core::task::repo_context::declare_work_target(&self.root, None, Some("main"))
                .unwrap();
        edit(&mut task);
        crate::store::open_task_store(&self.root).unwrap().add(&task).unwrap();
        // Distinct created_at order for the oldest-first tie break.
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    fn queued_tasks(&self) -> Vec<String> {
        let mut ids: Vec<String> = crate::store::open_spawn_queue_store(&self.root)
            .unwrap()
            .recent_spawn_lifecycle(SESSION, 50)
            .unwrap()
            .into_iter()
            .filter_map(|row| row.task_id)
            .collect();
        ids.sort();
        ids
    }

    fn supervisor_receipts(&self) -> usize {
        crate::store::open_prompt_queue_store(&self.root)
            .unwrap()
            .poll_for_target("supervisor", 50)
            .unwrap()
            .into_iter()
            .filter(|row| row.source == "autostaff")
            .count()
    }
}

/// The overnight incident: capacity sat idle while eligible bugs waited.
/// AC1-3: disabled spawns nothing; enabled fills exactly the free slots with
/// the highest-priority eligible tasks, then waits until a slot frees;
/// ineligible tasks are never staffed.
#[tokio::test]
async fn autostaff_fills_free_slots_with_eligible_tasks_only() {
    let fx = fixture();
    fx.live_worker("busy-worker");
    fx.task("cas-p1-old", 1, |_| {});
    fx.task("cas-p0", 0, |_| {});
    fx.task("cas-p1-new", 1, |_| {});
    fx.task("cas-p1-newer", 1, |_| {});
    fx.task("cas-p1-newest", 1, |_| {});
    fx.task("cas-p2", 2, |_| {});
    fx.task("cas-no-issue", 0, |task| task.description = "No citation".into());
    fx.task("cas-epic-target", 0, |task| {
        task.deliverables.work_target.as_mut().unwrap().target_branch = "epic/cas-old".into();
    });
    fx.task("cas-no-target", 0, |task| task.deliverables.work_target = None);
    fx.task("cas-blocked", 0, |task| task.status = TaskStatus::Blocked);
    fx.task("cas-feature", 0, |task| task.task_type = TaskType::Feature);

    fx.policy(false, 3);
    assert!(staff_pass(&fx.root, SESSION, Utc::now()).await.is_empty());
    assert!(fx.queued_tasks().is_empty());

    fx.policy(true, 3);
    let decisions = staff_pass(&fx.root, SESSION, Utc::now()).await;
    assert_eq!(
        decisions,
        vec![
            Decision::Spawned { task_id: "cas-p0".into() },
            Decision::Spawned { task_id: "cas-p1-old".into() },
        ]
    );
    assert_eq!(fx.queued_tasks(), ["cas-p0", "cas-p1-old"]);
    assert_eq!(fx.supervisor_receipts(), 2);

    let decisions = staff_pass(&fx.root, SESSION, Utc::now()).await;
    assert!(matches!(decisions[..], [Decision::Full { live: 1, booting: 2, cap: 3 }]), "{decisions:?}");

    // One spawn dies before registering: its slot is refilled once.
    let queue = crate::store::open_spawn_queue_store(&fx.root).unwrap();
    let failed = queue.recent_spawn_lifecycle(SESSION, 50).unwrap()[0].id;
    queue
        .record_spawn_state(failed, cas_store::SpawnLifecycleState::Failed, None, Some("pane died"))
        .unwrap();
    let decisions = staff_pass(&fx.root, SESSION, Utc::now()).await;
    assert_eq!(decisions, vec![Decision::Spawned { task_id: "cas-p1-new".into() }]);
    assert_eq!(fx.queued_tasks(), ["cas-p0", "cas-p1-new", "cas-p1-old"]);
}

struct FakeGithub;

impl GithubCounts for FakeGithub {
    fn merged_prs(&self, _since: DateTime<Utc>) -> Option<u64> {
        Some(4)
    }
    fn closed_issues(&self, _since: DateTime<Utc>) -> Option<u64> {
        Some(3)
    }
}

/// AC4: once a local day at 7 AM, the operator gets the four numbers.
#[tokio::test]
async fn morning_report_carries_the_four_numbers_once_a_day() {
    let fx = fixture();
    fx.policy(true, 6);
    let today = Local::now().date_naive();
    let at = |hour, minute| {
        today.and_hms_opt(hour, minute, 0).unwrap().and_local_timezone(Local).unwrap().with_timezone(&Utc)
    };
    let mut state = State::default();
    state.sample(at(1, 0), 2);
    state.sample(at(4, 0), 4);
    state.staffed.insert("cas-overnight".into(), at(4, 0));
    save_state(&fx.root, SESSION, &state);

    assert_eq!(morning_report_with(&fx.root, SESSION, at(6, 59), &FakeGithub), None);
    let report = morning_report_with(&fx.root, SESSION, at(7, 0), &FakeGithub).unwrap();
    assert_eq!((report.since, report.cap), (at(1, 0), 6));
    assert!((report.average_live - 3.0).abs() < 1e-9, "{report:?}");
    assert_eq!((report.merged_prs, report.closed_issues, report.auto_spawns), (Some(4), Some(3), 1));
    assert_eq!(morning_report_with(&fx.root, SESSION, at(7, 30), &FakeGithub), None);
}
