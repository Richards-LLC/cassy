//! Fixtures shared by `mcp_tests::factory_autostaff` and `cas-cli/src/delivery_app_tests/factory_autostaff.rs`.

use std::path::PathBuf;
use cas_types::{Agent, AgentRole, Priority, Task, TaskType};

pub const SESSION: &str = "autostaff-fixture";

pub struct Fixture {
    pub _env: crate::test_env_guard::TestEnvGuard,
    pub _project: tempfile::TempDir,
    pub root: PathBuf,
}

pub fn fixture() -> Fixture {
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
    pub fn policy(&self, enabled: bool, max_workers: usize) {
        let mut config = crate::config::Config::load(&self.root).unwrap();
        let factory = config.factory.get_or_insert_with(Default::default);
        factory.autostaff.enabled = enabled;
        factory.autostaff.max_workers = max_workers;
        config.save(&self.root).unwrap();
    }

    pub fn live_worker(&self, name: &str) {
        let mut agent = Agent::new(format!("{name}-id"), name.to_string());
        agent.role = AgentRole::Worker;
        agent.factory_session = Some(SESSION.to_string());
        agent.heartbeat();
        crate::store::open_agent_store(&self.root).unwrap().register(&agent).unwrap();
    }

    pub fn task(&self, id: &str, priority: i32, edit: impl FnOnce(&mut Task)) {
        let mut task = Task::new(id.to_string(), format!("Fix {id}"));
        task.task_type = TaskType::Bug;
        task.priority = Priority(priority);
        task.description = format!("Reported in https://github.com/o/r/issues/{}", id.len() + priority as usize);
        task.deliverables.work_target =
            crate::tools::core::task::repo_context::declare_work_target(&self.root, None, Some("main"))
                .unwrap();
        edit(&mut task);
        crate::store::open_task_store(&self.root).unwrap().add(&task).unwrap();
        // Distinct created_at order for the oldest-first tie break.
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    pub fn queued_tasks(&self) -> Vec<String> {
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

    pub fn supervisor_receipts(&self) -> usize {
        crate::store::open_prompt_queue_store(&self.root)
            .unwrap()
            .poll_for_target("supervisor", 50)
            .unwrap()
            .into_iter()
            .filter(|row| row.source == "autostaff")
            .count()
    }
}
