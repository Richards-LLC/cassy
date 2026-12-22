//! Real delivery read → WorkerIdle prompt regressions; only GitHub is stubbed.
use super::*;
use cas_factory::ActiveLeaseSummary;
use cas_types::{Task, TaskStatus, WorkTarget};

pub fn git(repo: &Path, args: &[&str]) -> String {
    let output = crate::bounded_process::Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.test",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

pub struct Fixture {
    pub repo: tempfile::TempDir,
    remote: tempfile::TempDir,
    pub app: FactoryApp,
    pub event: DirectorEvent,
    pub _env: crate::test_env_guard::TestEnvGuard,
}

impl Fixture {
    pub fn new() -> Self {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let repo = tempfile::tempdir().unwrap();
        let remote = tempfile::tempdir().unwrap();
        git(remote.path(), &["init", "-q", "--bare"]);
        git(repo.path(), &["init", "-q", "-b", "epic/test"]);
        git(
            repo.path(),
            &["remote", "add", "origin", remote.path().to_str().unwrap()],
        );
        std::fs::write(repo.path().join("base.rs"), "// base\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "base"]);
        git(repo.path(), &["push", "-q", "origin", "epic/test"]);
        git(repo.path(), &["switch", "-qc", "factory/merge-w"]);
        std::fs::write(repo.path().join("delivery.rs"), "// delivery\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-qm", "cas-9efb-test delivery"]);
        git(repo.path(), &["push", "-q", "origin", "factory/merge-w"]);
        // Git fetches a local bare server; GitHub queries retain an explicit origin.
        git(
            repo.path(),
            &[
                "config",
                &format!("url.{}.insteadOf", remote.path().display()),
                "https://github.com/acme/cas.git",
            ],
        );
        git(
            repo.path(),
            &[
                "remote",
                "set-url",
                "origin",
                "https://github.com/acme/cas.git",
            ],
        );
        let cas_dir = crate::store::init_cas_dir(repo.path()).unwrap();
        env.set("CAS_ROOT", &cas_dir);
        let mut task = Task::new("cas-9efb-test".into(), "parked delivery".into());
        task.status = TaskStatus::AwaitingMerge;
        task.assignee = Some("merge-w".into());
        task.deliverables.factory_branch_anchor = Some(git(repo.path(), &["rev-parse", "HEAD"]));
        task.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:fixture".into(),
            target_branch: "epic/test".into(),
        });
        crate::store::open_task_store_local(&cas_dir)
            .unwrap()
            .add(&task)
            .unwrap();
        let mut worker = cas_types::Agent::new("merge-w".into(), "merge-w".into());
        worker.role = cas_types::AgentRole::Worker;
        crate::store::open_agent_store(&cas_dir)
            .unwrap()
            .register(&worker)
            .unwrap();
        let mut data =
            DirectorData::load_with_stores_for_project(&cas_dir, None, false, None, None).unwrap();
        data.agent_id_to_name
            .insert("merge-w".into(), "merge-w".into());
        let mut app = FactoryApp::for_test_at(cas_dir.clone());
        app.add_worker_name_for_test("merge-w");
        app.set_director_data_for_test(data);
        let event = DirectorEvent::WorkerIdle {
            worker: "merge-w".into(),
            active_task: Some(ActiveLeaseSummary {
                task_id: task.id,
                task_title: task.title,
                task_status: task.status,
                close_rejected_reason: Some("MERGE REQUIRED".into()),
            }),
        };
        let gh = cas_dir.join("gh-fixture");
        crate::test_paths::warm_stub(
            &gh,
            "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{\"nameWithOwner\":\"acme/cas\"}'; else printf '%s\\n' \"$*\" >> .cas/gh-requests; cat .cas/ci.json; fi\n",
        );
        env.set(crate::github_issue_attach::GH_BIN_ENV, gh);
        let fixture = Self {
            repo,
            remote,
            app,
            event,
            _env: env,
        };
        fixture.ci(Some("success"));
        fixture
    }

    pub fn in_progress(&mut self) {
        let store = crate::store::open_task_store_local(&self.app.cas_dir).unwrap();
        let mut task = store.get("cas-9efb-test").unwrap();
        task.status = TaskStatus::InProgress;
        store.update(&task).unwrap();
        assert!(crate::store::open_agent_store(&self.app.cas_dir).unwrap()
            .try_claim(&task.id, "merge-w", 600, None).unwrap().is_success());
        let DirectorEvent::WorkerIdle { active_task: Some(active), .. } = &mut self.event else {
            panic!("fixture must carry the active delivery");
        };
        active.task_status = TaskStatus::InProgress;
        active.close_rejected_reason = None;
        // A real terminal turn in this fixture's own account makes liveness idle.
        // Without it the generic liveness gate suppresses the relay before CI is read.
        let account = self.app.cas_dir.join("worker-account");
        let sessions = account.join("sessions/2026/10/17");
        std::fs::create_dir_all(&sessions).unwrap();
        let session = "019f84af-3121-7950-ba14-b01db2dad6c7";
        let clone = self.repo.path().canonicalize().unwrap();
        let meta = serde_json::json!({"timestamp":"2026-10-17T19:00:00Z", "type":"session_meta",
            "payload":{"session_id":session, "cwd":clone, "originator":"codex-tui", "source":"cli"}});
        let done = serde_json::json!({"timestamp":"2026-10-17T19:00:01Z", "type":"event_msg",
            "payload":{"type":"task_complete"}});
        std::fs::write(sessions.join(format!("rollout-2026-10-17T19-00-00-{session}.jsonl")),
            format!("{meta}\n{done}\n")).unwrap();
        let agents = crate::store::open_agent_store(&self.app.cas_dir).unwrap();
        let mut worker = agents.get("merge-w").unwrap();
        worker.cc_session_id = Some(session.into());
        worker.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
        worker.metadata.insert("worker_cli".into(), "codex".into());
        worker.metadata.insert("clone_path".into(), clone.to_str().unwrap().into());
        worker.metadata.insert("worker_account_dir".into(), account.to_str().unwrap().into());
        agents.update(&worker).unwrap();
        self.mark_ready("cas-9efb-test");
    }

    fn mark_ready(&self, task_id: &str) {
        let store = crate::store::open_task_store_local(&self.app.cas_dir).unwrap();
        let mut task = store.get(task_id).unwrap();
        let tip = git(self.repo.path(), &["rev-parse", "HEAD"]);
        task.notes.push_str(&format!(
            "\n[2026-10-29 09:07] 📝 PROGRESS status: ready\ntip: {tip}\n"
        ));
        store.update(&task).unwrap();
    }

    pub fn ci(&self, conclusion: Option<&str>) {
        std::fs::write(
            self.app.cas_dir.join("ci.json"),
            serde_json::json!({"check_runs": [{
                "name": "Scoped Validation (factory/PR)",
                "status": if conclusion.is_some() { "completed" } else { "in_progress" },
                "conclusion": conclusion,
                "html_url": "https://github.com/acme/cas/actions/runs/123",
            }]})
            .to_string(),
        )
        .unwrap();
    }

    pub fn relay(&mut self) -> Vec<Prompt> {
        self.app
            .revalidate_and_prompt_for_delivery(std::slice::from_ref(&self.event))
            .1
    }

    pub fn advance_target(&self, merge: bool) {
        let integration = tempfile::tempdir().unwrap();
        git(
            integration.path(),
            &[
                "clone",
                "-q",
                "-b",
                "epic/test",
                self.remote.path().to_str().unwrap(),
                ".",
            ],
        );
        if merge {
            git(
                integration.path(),
                &["merge", "-q", "--ff-only", "origin/factory/merge-w"],
            );
        } else {
            std::fs::write(integration.path().join("other.rs"), "// unrelated\n").unwrap();
            git(integration.path(), &["add", "."]);
            git(integration.path(), &["commit", "-qm", "other task"]);
        }
        git(integration.path(), &["push", "-q", "origin", "epic/test"]);
    }

    /// Serve `https://github.com/acme/cas.git` from `to` instead of `from`.
    fn reroute_origin(&self, from: &Path, to: &Path) {
        let key = |path: &Path| format!("url.{}.insteadOf", path.display());
        git(self.repo.path(), &["config", "--unset-all", &key(from)]);
        git(
            self.repo.path(),
            &["config", &key(to), "https://github.com/acme/cas.git"],
        );
    }
}

// app-test #[test]
pub fn cas_adbb_merge_readiness_requires_work_after_the_current_task_start() {
    for (binding, new_work) in [
        ("current", false), ("current", true),
        ("legacy", false), ("legacy", true),
        ("previous-worker", false), ("previous-worker", true),
        ("previous-branch", false), ("previous-branch", true),
    ] {
        let recorded_start = binding != "legacy";
        let mut f = Fixture::new();
        f.in_progress();
        let old_tip = git(f.repo.path(), &["rev-parse", "HEAD"]);
        f.advance_target(true);
        git(f.repo.path(), &["fetch", "-q", "origin", "epic/test"]);
        git(f.repo.path(), &["merge-base", "--is-ancestor", &old_tip, "origin/epic/test"]);
        git(f.repo.path(), &["branch", "epic/next", "HEAD^"]);
        git(f.repo.path(), &["push", "-q", "origin", "epic/next"]);
        let tasks = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
        let mut previous = tasks.get("cas-9efb-test").unwrap();
        previous.status = TaskStatus::Closed;
        tasks.update(&previous).unwrap();
        let agents = crate::store::open_agent_store(&f.app.cas_dir).unwrap();
        agents.release_lease(&previous.id, "merge-w").unwrap();
        let mut next = Task::new("cas-adbb-next".into(), "work in another epic".into());
        next.status = TaskStatus::InProgress;
        next.assignee = Some("merge-w".into());
        let target = WorkTarget { repo_selector: "project:fixture".into(), target_branch: "epic/next".into() };
        next.deliverables.work_target = Some(target.clone());
        if recorded_start {
            next.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                work_target: target,
                assignee: if binding == "previous-worker" { "old-worker" } else { "merge-w" }.into(),
                branch: match binding {
                    "previous-worker" => "factory/old-worker",
                    "previous-branch" => "factory/merge-w-old",
                    _ => "factory/merge-w",
                }.into(),
                base_sha: old_tip.clone(),
            });
        }
        tasks.add(&next).unwrap();
        assert!(agents.try_claim(&next.id, "merge-w", 600, None).unwrap().is_success());
        if new_work {
            std::fs::write(f.repo.path().join("next.rs"), "// new task work\n").unwrap();
            git(f.repo.path(), &["add", "next.rs"]);
            // Recorded graph attribution needs no message convention; older
            // tasks without a start boundary still have explicit task identity.
            let message = if matches!(binding, "current" | "previous-worker") { "new task work".into() } else { format!("{} new task work", next.id) };
            git(f.repo.path(), &["commit", "-qm", &message]);
            git(f.repo.path(), &["push", "-q", "origin", "factory/merge-w"]);
            if binding == "previous-worker" {
                // Commit capture on the new holder binds this task's work,
                // even when an older runtime retained the previous start.
                next.deliverables.factory_branch_anchor = Some(git(f.repo.path(), &["rev-parse", "HEAD"]));
                tasks.update(&next).unwrap();
            }
            f.mark_ready(&next.id);
        }
        let data = DirectorData::load_with_stores_for_project(&f.app.cas_dir, None, false, None, None).unwrap();
        f.app.set_director_data_for_test(data);
        let events = f.app.merge_alert_retry_events_at(Utc::now());
        assert!(events.iter().any(|event| matches!(event, DirectorEvent::WorkerIdle {
            active_task: Some(active), ..
        } if active.task_id == next.id)), "the real retry path must probe the new assignment");
        let (_, prompts, _) = f.app.revalidate_and_prompt_for_delivery(&events);
        let ready: Vec<_> = prompts.iter().filter(|prompt| prompt.is_merge_ready()).collect();
        // pin: the director emits one merge action for current work and none for a preceding delivery.
        assert_eq!(ready.len(), usize::from(new_work), "binding={binding}, new_work={new_work}; prior merged delivery={old_tip}; prompts={:?}", prompts.iter().map(|prompt| &prompt.text).collect::<Vec<_>>());
        if let Some(prompt) = ready.first() {
            let evidence = prompt.merge_alert.as_ref().unwrap();
            assert_eq!(evidence.task_id, next.id);
            assert_eq!(evidence.factory_tip, git(f.repo.path(), &["rev-parse", "HEAD"]));
            if binding == "current" {
                // A source rebind to this tip withdraws readiness even when a
                // durable READY receipt and successful probe already exist.
                next.deliverables.factory_branch_start.as_mut().unwrap().base_sha = evidence.factory_tip.clone();
                tasks.update(&next).unwrap();
                let (_, cached, _) = f.app.revalidate_and_prompt_for_delivery(&events);
                assert!(
                    cached.iter().all(|prompt| !prompt.is_merge_ready()),
                    "start rebinding must invalidate cached attribution"
                );
            }
        }
    }
}

// app-test #[test]
pub fn cas_65e8_settled_lanes_stop_probing_and_ready_survives_restart() {
    let mut f = Fixture::new();
    f.in_progress();
    let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
    let mut second = store.get("cas-9efb-test").unwrap();
    second.id = "cas-second".into();
    second.assignee = Some("merge-v".into());
    second.deliverables.factory_branch_anchor = None;
    store.add(&second).unwrap();
    let agents = crate::store::open_agent_store(&f.app.cas_dir).unwrap();
    let mut worker = cas_types::Agent::new("merge-v".into(), "merge-v".into());
    worker.role = cas_types::AgentRole::Worker;
    agents.register(&worker).unwrap();
    assert!(agents.try_claim(&second.id, &worker.id, 600, None).unwrap().is_success());
    git(f.repo.path(), &["branch", "factory/merge-v"]);
    git(f.repo.path(), &["push", "-q", "origin", "factory/merge-v"]);
    f.app.add_worker_name_for_test("merge-v");
    let data = DirectorData::load_with_stores_for_project(&f.app.cas_dir, None, false, None, None).unwrap();
    f.app.set_director_data_for_test(data);
    let events = vec![f.event.clone(), DirectorEvent::WorkerIdle {
        worker: worker.name,
        active_task: Some(ActiveLeaseSummary {
            task_id: second.id, task_title: second.title, task_status: second.status,
            close_rejected_reason: None,
        }),
    }];
    // The second lane retains its failed SHA while only the corrected SHA's
    // GitHub run changes. Keep this at the real external-service boundary.
    let old_tip = git(f.repo.path(), &["rev-parse", "factory/merge-v"]);
    f.ci(Some("failure"));
    std::fs::copy(f.app.cas_dir.join("ci.json"), f.app.cas_dir.join("old-ci.json")).unwrap();
    crate::test_paths::warm_stub(&f.app.cas_dir.join("gh-fixture"), &format!(
        "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/cas\"}}'; else printf '%s\\n' \"$*\" >> .cas/gh-requests; case \"$*\" in *{old_tip}*) cat .cas/old-ci.json;; *) cat .cas/ci.json;; esac; fi\n"
    ));
    let trace = f.app.cas_dir.join("git-trace.log");
    f._env.set("GIT_TRACE", &trace);
    let counts = |f: &Fixture| {
        let fetches = std::fs::read_to_string(&trace).unwrap_or_default().lines()
            .filter(|line| line.contains("built-in: git fetch ")).count();
        let ci = std::fs::read_to_string(f.app.cas_dir.join("gh-requests")).unwrap_or_default().lines().count();
        (fetches, ci)
    };
    f.ci(Some("failure"));
    f.app.revalidate_and_prompt_for_delivery(&events);
    let settled = counts(&f);
    assert!(settled.0 > 0 && settled.1 > 0);
    f.app.revalidate_and_prompt_for_delivery(&events);
    assert_eq!(counts(&f), settled);

    std::fs::write(f.repo.path().join("delivery.rs"), "// new pushed tip\n").unwrap();
    git(f.repo.path(), &["commit", "-qam", "cas-9efb-test correction"]);
    git(f.repo.path(), &["push", "-q", "origin", "factory/merge-w"]);
    f.mark_ready("cas-9efb-test");
    f.ci(None);
    f.app.revalidate_and_prompt_for_delivery(&events);
    let pending = counts(&f);
    assert_eq!(pending.1 - settled.1, 1);
    f.ci(Some("success"));
    let (_, ready, _) = f.app.revalidate_and_prompt_for_delivery(&events);
    assert_eq!(ready.iter().filter(|prompt| prompt.merge_alert.is_some()).count(), 1);
    let signalled = counts(&f);
    f.app.revalidate_and_prompt_for_delivery(&events);
    assert_eq!(counts(&f), signalled);

    let data = DirectorData::load_with_stores_for_project(&f.app.cas_dir, None, false, None, None).unwrap();
    f.app = FactoryApp::for_test_at(f.app.cas_dir.clone());
    for name in ["merge-w", "merge-v"] { f.app.add_worker_name_for_test(name); }
    f.app.set_director_data_for_test(data);
    let (_, restarted, _) = f.app.revalidate_and_prompt_for_delivery(&events);
    assert!(restarted.iter().all(|prompt| prompt.merge_alert.is_none()));
    // The red lane may need its first observation in the new process, but the
    // already-signalled green lane must not contact Git or GitHub again.
    let after_restart = counts(&f);
    assert_eq!(after_restart.1 - signalled.1, 1);
    f.app.revalidate_and_prompt_for_delivery(&events);
    assert_eq!(counts(&f), after_restart);
    std::fs::write(f.repo.path().join("delivery.rs"), "// already merged correction\n").unwrap();
    git(f.repo.path(), &["commit", "-qam", "cas-9efb-test merged correction"]);
    git(f.repo.path(), &["push", "-q", "origin", "factory/merge-w"]);
    f.mark_ready("cas-9efb-test");
    f.advance_target(true);
    f.app.revalidate_and_prompt_for_delivery(&events[..1]);
    let merged = counts(&f);
    f.app.merge_alert_retries.now = Some(Utc::now() + chrono::Duration::hours(1));
    f.app.revalidate_and_prompt_for_delivery(&events[..1]);
    assert_eq!(counts(&f), merged);
    let receipts = f.app.cas_dir.join("receipts/merge-ready");
    assert_eq!(std::fs::read_dir(&receipts).unwrap().count(), 1);
    let mut closed = store.get("cas-9efb-test").unwrap();
    closed.status = TaskStatus::Closed;
    store.update(&closed).unwrap();
    f.app.merge_alert_retries.now = Some(Utc::now() + chrono::Duration::hours(2));
    f.app.revalidate_and_prompt_for_delivery(&events[..1]);
    assert_eq!(std::fs::read_dir(&receipts).unwrap().count(), 0);
}

/// cas-97dc: the worker finished an earlier turn (its rollout ends in
/// task_complete) and the relay queued while cas-9efb-test was parked reaches
/// the consumer. Control: with that delivery still the worker's task, the relay
/// is emitted, so nothing in this fixture suppresses it. Then cas-9efb-test
/// stays parked as the PREVIOUS task and the worker is assigned a second,
/// distinct task with no delivery, no ready declaration and no pushed work. The
/// consumer must keep the relay on the parked delivery (GH #1731 §3) and emit
/// nothing that names or claims a delivery for the new task.
// app-test #[test]
pub fn cas_97dc_new_assignment_after_task_complete_gets_no_pending_delivery_relay() {
    let mut f = Fixture::new();
    let parked_relay = f.event.clone();
    let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
    let agents = crate::store::open_agent_store(&f.app.cas_dir).unwrap();
    let parked = store.get("cas-9efb-test").unwrap();
    // The idle basis: the worker's own rollout ends in task_complete.
    f.in_progress();
    // Control: the same worker and idle basis with the delivery parked again.
    let mut again = store.get("cas-9efb-test").unwrap();
    again.status = TaskStatus::AwaitingMerge;
    again.deliverables = parked.deliverables.clone();
    store.update(&again).unwrap();
    agents.release_lease("cas-9efb-test", "merge-w").unwrap();
    f.event = parked_relay.clone();
    assert!(f.relay().iter().any(|prompt| prompt.retract_task.as_deref() == Some("cas-9efb-test")),
        "the fixture must emit the parked delivery's relay, or the check below proves nothing");

    // The next assignment: a distinct task, claimed by the same worker, in
    // progress from the lane's current tip, with nothing delivered for it.
    let repo = f.repo.path();
    let mut next = Task::new("cas-9efb-next".into(), "next assignment".into());
    next.assignee = Some("merge-w".into());
    next.deliverables.work_target = parked.deliverables.work_target.clone();
    next.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: parked.deliverables.work_target.clone().unwrap(),
        assignee: "merge-w".into(),
        branch: "factory/merge-w".into(),
        base_sha: git(repo, &["rev-parse", "factory/merge-w"]),
    });
    store.add(&next).unwrap();
    // Started the way Fixture::in_progress does it: the store update to
    // InProgress is what emits TaskStarted, then the worker claims it.
    next.status = TaskStatus::InProgress;
    store.update(&next).unwrap();
    assert!(agents.try_claim("cas-9efb-next", "merge-w", 600, None).unwrap().is_success());
    assert_eq!(store.get("cas-9efb-test").unwrap().status, TaskStatus::AwaitingMerge);

    let (events, prompts, _) = f.app.revalidate_and_prompt_for_delivery(std::slice::from_ref(&parked_relay));
    let targets: Vec<_> = events.iter().filter_map(|event| match event {
        DirectorEvent::WorkerIdle { active_task: Some(active), .. } => Some(active.task_id.as_str()),
        _ => None,
    }).collect();
    // GH #1731 §3: the relay was detected on the parked delivery. It stays
    // about that delivery and never names the new assignment, whose idle
    // basis would be the previous task's task_complete.
    assert_eq!(targets, ["cas-9efb-test"], "the stale relay must stay about its parked delivery: {events:?}");
    assert!(prompts.iter().all(|prompt| prompt.retract_task.as_deref() != Some("cas-9efb-next")
            && !prompt.text.contains("cas-9efb-next")),
        "a task with nothing delivered has no delivery to report");
}

// app-test #[test]
pub fn cas_619c_in_progress_pushed_green_tip_without_worker_ready_is_not_merge_ready() {
    let mut f = Fixture::new();
    f.in_progress();
    let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
    let mut task = store.get("cas-9efb-test").unwrap();
    task.execution_note = None;
    task.notes.clear();
    task.deliverables.factory_branch_anchor = None;
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: task.deliverables.work_target.clone().unwrap(),
        assignee: "merge-w".into(),
        branch: "factory/merge-w".into(),
        base_sha: git(f.repo.path(), &["rev-parse", "epic/test"]),
    });
    store.update(&task).unwrap();
    let tip = git(f.repo.path(), &["rev-parse", "factory/merge-w"]);
    assert_eq!(tip, git(f.repo.path(), &["rev-parse", "origin/factory/merge-w"]));
    f.ci(Some("success"));

    assert!(f.relay().iter().all(|prompt| !prompt.is_merge_ready()),
        "an ordinary in-progress task has not declared completion merely by pushing green CI");

    // cas-fc42: the worker's ready contract usually names a short SHA.
    task.notes = format!("[2026-10-29 09:07] 📝 PROGRESS status: ready\ntip: {} on factory/merge-w; worktree: clean", &tip[..9]);
    store.update(&task).unwrap();
    assert_eq!(f.relay().iter().filter(|prompt| prompt.is_merge_ready()).count(), 1,
        "the worker's ready contract, short SHA included, must enable the pre-park signal");
}

/// Green lane CI can omit the newly failing test; only the worker can mark
/// this test-first checkpoint complete. Exercise producer, cache and release.
// app-test #[test]
pub fn cas_229a_red_checkpoint_never_becomes_a_merge_ready_delivery() {
    let mut f = Fixture::new();
    f.in_progress();
    let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
    let mut task = store.get("cas-9efb-test").unwrap();
    task.execution_note = Some("test-first".into());
    task.deliverables.factory_branch_anchor = None;
    // A started test-first task records its graph boundary before its red
    // checkpoint; completion readiness and commit attribution are separate.
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: task.deliverables.work_target.clone().unwrap(),
        assignee: "merge-w".into(),
        branch: "factory/merge-w".into(),
        base_sha: git(f.repo.path(), &["rev-parse", "epic/test"]),
    });
    let tip = git(f.repo.path(), &["rev-parse", "HEAD"]);
    // Replace the fixture delivery with a real test-only, intentionally red
    // commit. Its lane CI fixture remains green because that lane skips it.
    git(f.repo.path(), &["reset", "--hard", "epic/test"]);
    std::fs::write(f.repo.path().join("regression_test.rs"), "#[test] fn regression() { assert!(false); }\n").unwrap();
    git(f.repo.path(), &["add", "regression_test.rs"]);
    git(f.repo.path(), &["commit", "-qm", "test: red test-first checkpoint"]);
    git(f.repo.path(), &["push", "-q", "--force", "origin", "factory/merge-w"]);
    let checkpoint = git(f.repo.path(), &["rev-parse", "HEAD"]);
    assert_ne!(tip, checkpoint);
    for (status, methodology, notes) in [
        (TaskStatus::InProgress, Some("test-first"), String::new()),
        (TaskStatus::InProgress, Some("test-first"),
            format!("[2026-10-28 12:00] 📝 PROGRESS Red test-only checkpoint {checkpoint}.")),
        (TaskStatus::Blocked, None,
            format!("[2026-10-28 12:00] 📝 PROGRESS Test-only checkpoint {checkpoint}.\nImplementation pending.")),
        (TaskStatus::InProgress, None,
            format!("[2026-10-28 12:00] 📝 PROGRESS {checkpoint} is not merge-ready.")),
        (TaskStatus::InProgress, Some("test-first"),
            format!("[2026-10-28 12:00] 📝 PROGRESS PASS {tip}: previous delivery complete.")),
    ] {
        task.status = status;
        task.execution_note = methodology.map(str::to_string);
        task.notes = notes;
        store.update(&task).unwrap();
        let prompts = f.relay();
        assert!(prompts.iter().all(|prompt| !prompt.is_merge_ready()),
            "a test-first checkpoint is not a completed delivery: {prompts:?}");
    }
    // Passing a selected compile/test does not complete the delivery. A later
    // ordinary receipt must not lift an earlier incomplete checkpoint.
    for receipt in [
        format!("check: PASS {checkpoint} packages=cas"),
        format!("test: PASS {checkpoint} cas test(existing_test) 1"),
        format!("PASS {checkpoint}: selected test passed"),
        format!("Example completion contract, not submitted:\nstatus: ready\ntip: {checkpoint}"),
    ] {
        task.notes = format!("[2026-10-28 12:00] 📝 PROGRESS Red test-only checkpoint {checkpoint}.\n\n[2026-10-28 12:01] 📝 PROGRESS {receipt}\nNew regression still pending.");
        store.update(&task).unwrap();
        let prompts = f.relay();
        assert!(prompts.iter().all(|prompt| !prompt.is_merge_ready()));
    }
    task.notes.push_str(&format!("\n\n[2026-10-28 12:00] 📝 PROGRESS\nstatus: ready\ntip: {tip} on factory/merge-w\nproof: comparing with {checkpoint}"));
    store.update(&task).unwrap();
    assert!(f.relay().iter().all(|prompt| !prompt.is_merge_ready()));
    // Completion may be recorded before park. It must invalidate the settled
    // negative read and produce one immediate signal without a new commit.
    task.notes.push_str(&format!("\n\n[2026-10-28 12:01] 📝 PROGRESS status: ready\ntip: {checkpoint} on factory/merge-w\nproof: completed test-only correction; regression green."));
    store.update(&task).unwrap();
    let mut ready = f.relay().into_iter().find(|prompt| prompt.is_merge_ready())
        .expect("worker completion enables the pre-park signal");
    assert!(f.relay().iter().all(|prompt| !prompt.is_merge_ready()));
    // A later checkpoint correction must withdraw a signal already cached,
    // receipted and queued, even though the Git tip and lane CI did not move.
    task.notes.push_str(&format!("\n\n[2026-10-28 12:02] 📝 PROGRESS Correction: {checkpoint} remains a red checkpoint, not merge-ready."));
    store.update(&task).unwrap();
    assert!(!f.app.refresh_prompt_for_delivery(&mut ready));
    assert!(f.relay().iter().all(|prompt| !prompt.is_merge_ready()));
    task.notes.push_str(&format!("\n\n[2026-10-28 12:03] 📝 PROGRESS\nstatus: ready\ntip: {checkpoint}"));
    store.update(&task).unwrap();
    assert!(f.app.refresh_prompt_for_delivery(&mut ready));
    // Same-tip completion must not duplicate the wake.
    assert!(f.relay().iter().all(|prompt| !prompt.is_merge_ready()));
    // Parking the already-signalled tip must not create a second wake.
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(checkpoint);
    store.update(&task).unwrap();
    let DirectorEvent::WorkerIdle { active_task: Some(active), .. } = &mut f.event else { unreachable!() };
    active.task_status = TaskStatus::AwaitingMerge;
    assert!(f.relay().iter().all(|prompt| !prompt.is_merge_ready()));
    drop(f);

    // A distinct parked delivery is an explicit completion boundary, even
    // with historical incomplete notes. It must still signal exactly once.
    let mut parked = Fixture::new();
    let store = crate::store::open_task_store_local(&parked.app.cas_dir).unwrap();
    let mut task = store.get("cas-9efb-test").unwrap();
    task.execution_note = Some("test-first".into());
    task.notes = "[2026-10-28 12:00] 📝 PROGRESS Red test-only checkpoint, not merge-ready.".into();
    store.update(&task).unwrap();
    assert_eq!(parked.relay().iter().filter(|prompt| prompt.is_merge_ready()).count(), 1);
    assert!(parked.relay().iter().all(|prompt| !prompt.is_merge_ready()));
}

// app-test #[test]
pub fn cas_20d3_green_pushed_tip_signals_once_when_park_was_refused() {
    for status in [TaskStatus::InProgress, TaskStatus::Blocked] {
        let mut f = Fixture::new();
        f.in_progress();
        let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
        let mut task = store.get("cas-9efb-test").unwrap();
        task.status = status;
        // A refused park leaves the task active, with no parked branch or tip.
        task.deliverables.factory_branch_anchor = None;
        task.notes = "Close rejected: FAST ROWS REQUIRED".into();
        store.update(&task).unwrap();
        // The worker separately declares completion after the park refusal;
        // a rejected close by itself does not authorize the merge signal.
        f.mark_ready(&task.id);
        task = store.get(&task.id).unwrap();
        if status == TaskStatus::Blocked {
            git(f.repo.path(), &["switch", "-qc", "factory/merge-w-cas-9efb-test"]);
            git(f.repo.path(), &["push", "-q", "origin", "factory/merge-w-cas-9efb-test"]);
        }
        let branch = git(f.repo.path(), &["branch", "--show-current"]);
        let data = DirectorData::load_with_stores_for_project(
            &f.app.cas_dir, None, false, None, None,
        ).unwrap();
        f.app.set_director_data_for_test(data);
        let now = Utc::now();
        f.app.merge_alert_retries.now = Some(now);
        // A shared unfiltered snapshot cannot dispatch another supervisor's lane.
        let workers = std::mem::take(&mut f.app.worker_names);
        assert!(f.app.merge_alert_retry_events_at(now).is_empty());
        f.app.worker_names = workers;
        // No WorkerIdle, close, or merge_request event precedes this probe.
        let events = f.app.merge_alert_retry_events_at(now);
        for ci in [None, Some("failure")] {
            f.ci(ci);
            let (_, prompts, _) = f.app.revalidate_and_prompt_for_delivery(&events);
            assert!(prompts.iter().all(|prompt| prompt.merge_alert.is_none()));
        }
        // A settled failure is revisited on the slow same-SHA CI rerun cadence.
        f.app.merge_alert_retries.now = Some(now + chrono::Duration::minutes(10));
        f.ci(Some("success"));
        let (_, mut prompts, _) = f.app.revalidate_and_prompt_for_delivery(&events);
        assert_eq!(prompts.len(), 1, "{status:?}");
        let prompt = &mut prompts[0];
        // pin: this heading is the supervisor's immediate merge trigger.
        assert!(prompt.text.contains("READY TO MERGE"), "{}", prompt.text);
        assert_eq!(prompt.merge_alert.as_ref().unwrap().factory_branch, branch);
        // pin: merge guidance must identify the resolved target and executable action.
        assert!(prompt.text.contains("epic/test"), "{}", prompt.text);
        // pin: the supervisor merges directly without a worker relay.
        assert!(prompt.text.contains("worktree_merge"), "{}", prompt.text);
        assert!(f.app.refresh_prompt_for_delivery(prompt));
        // Routing is production intent; localized wording cannot turn a green delivery red.
        prompt.text = prompt.text.replacen("READY TO MERGE", "Merge delivery now", 1);
        assert!(prompt.is_merge_ready());
        // The actual director producer, park relay and manual worker request
        // must reserve one shared wake, including before a task can park.
        let session = "readiness-fixture";
        let agents = crate::store::open_agent_store(&f.app.cas_dir).unwrap();
        let mut supervisor = cas_types::Agent::new("lead".into(), prompt.target.clone());
        supervisor.role = cas_types::AgentRole::Supervisor;
        supervisor.factory_session = Some(session.into());
        agents.register(&supervisor).unwrap();
        let mut worker = agents.get("merge-w").unwrap();
        worker.factory_session = Some(session.into());
        agents.update(&worker).unwrap();
        let queue = crate::store::open_prompt_queue_store(&f.app.cas_dir).unwrap();
        let director = crate::factory::daemon::runtime::delivery::enqueue_merge_ready_prompt(
            &f.app.cas_dir, session, prompt,
        ).unwrap().expect("merge-ready prompt must enqueue");
        let row = queue.queued_prompt(director).unwrap().unwrap();
        assert!(crate::factory::daemon::runtime::delivery::parse_merge_ready_prompt(
            &row.target, &row.prompt).unwrap().is_merge_ready());
        use crate::factory::daemon::runtime::queue_and_events::{read_row_facts, WakeSender, SupervisorWakeClass};
        assert!(matches!(read_row_facts(&f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &row).director_ready,
            Some(Ok(Some(_)))), "unparked green delivery remains actionable through the queue");
        assert_eq!(crate::factory::daemon::FactoryDaemon::supervisor_wake_class(
            &WakeSender::Daemon, &prompt.target, &row.source, &row.prompt), Some(SupervisorWakeClass::MergeRequest));
        assert_eq!(crate::factory::daemon::FactoryDaemon::supervisor_wake_class(
            &WakeSender::Unattributed, &prompt.target, &row.source, &row.prompt), None,
            "the director envelope cannot grant an unauthenticated wake");
        git(f.remote.path(), &["config", "uploadpack.hideRefs", &format!("refs/heads/{branch}")]);
        assert!(matches!(read_row_facts(&f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &row).director_ready,
            Some(Err(_))), "an unavailable source fetch defers the sole action instead of consuming it");
        git(f.remote.path(), &["config", "--unset", "uploadpack.hideRefs"]);
        assert!(matches!(read_row_facts(&f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &row).director_ready,
            Some(Ok(Some(_)))), "source recovery retains the original queued action");
        let head = &prompt.merge_alert.as_ref().unwrap().factory_tip;
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(head.clone());
        store.update(&task).unwrap();
        let lifecycle = format!(
            "<task-lifecycle transition=\"task_awaiting_merge\" task_id=\"{}\" old=\"in_progress\" new=\"awaiting_merge\" actor=\"merge-w\" notification_id=\"1\" occurrence=\"{}\" branch_tip=\"{head}\">MERGE REQUIRED</task-lifecycle>",
            task.id, Utc::now().to_rfc3339(),
        );
        queue.enqueue_idempotent("lifecycle-wake:1", &prompt.target, &lifecycle, Some(session), None, None,
            "park-1", Some(&cas_store::QueueOrigin::Daemon)).unwrap();
        let manual = format!(
            "manual proof remains readable\n<cas-merge-request>{{\"task_id\":\"{}\",\"branch_tip\":\"{head}\",\"target_branch\":\"epic/test\",\"target_branch_tip\":\"{}\"}}</cas-merge-request>",
            task.id, prompt.merge_alert.as_ref().unwrap().epic_sha,
        );
        let manual_id = queue.enqueue_urgent_with_outcome("merge-w", &prompt.target, &manual, Some(session), None, None,
            false, Some(&cas_store::QueueOrigin::RegisteredAgent { agent_id: worker.id.clone() })).unwrap().id();
        let rows = queue.peek_for_targets(&[&prompt.target], Some(session), 10).unwrap();
        assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), vec![director],
            "direct readiness and later park/manual evidence must create only one transport");
        let full = queue.poll_named_for_recipient(&prompt.target, Some(session), &[manual_id]).unwrap();
        // pin: explicit evidence reads preserve the complete submitted body.
        assert_eq!(full[0].prompt, manual, "manual evidence survives dedupe");
        // Restore this test's active-task scenario for its new-tip controls.
        task.status = status;
        task.deliverables.factory_branch_anchor = None;
        store.update(&task).unwrap();
        assert!(f.app.revalidate_and_prompt_for_delivery(&events).1.is_empty());
        std::fs::write(f.repo.path().join("delivery.rs"), "// next delivery\n").unwrap();
        git(f.repo.path(), &["commit", "-qam", "cas-9efb-test correction"]);
        let (_, unpushed, _) = f.app.revalidate_and_prompt_for_delivery(&events);
        assert!(unpushed.iter().all(|prompt| prompt.merge_alert.is_none()));
        assert!(!f.app.refresh_prompt_for_delivery(prompt));
        assert!(matches!(read_row_facts(&f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &row).director_ready,
            Some(Ok(None))), "a newer local tip withdraws queued readiness for the old tip");
        git(f.repo.path(), &["push", "-q", "origin", &branch]);
        f.mark_ready(&task.id);
        let (_, mut newer, _) = f.app.revalidate_and_prompt_for_delivery(&events);
        assert_eq!(newer.len(), 1);
        let next = crate::factory::daemon::runtime::delivery::enqueue_merge_ready_prompt(
            &f.app.cas_dir, session, &newer[0],
        ).unwrap().expect("newer pushed tip must enqueue");
        assert!(queue.peek_for_targets(&[&prompt.target], Some(session), 10).unwrap().iter().any(|row| row.id == next),
            "a different pushed tip gets its own action");
        let next_row = queue.queued_prompt(next).unwrap().unwrap();
        assert!(f.app.revalidate_and_prompt_for_delivery(&events).1.is_empty());
        git(f.repo.path(), &["push", "-q", "origin", "HEAD:epic/test"]);
        assert!(!f.app.refresh_prompt_for_delivery(&mut newer[0]));
        assert!(matches!(read_row_facts(&f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &next_row).director_ready,
            Some(Ok(None))), "integrated delivery must be withdrawn before queue transport");
    }
}

// app-test #[test]
pub fn cas_9efb_pending_ci_suppresses_worker_idle_merge_relay() {
    let mut f = Fixture::new();
    let now = Utc::now();
    f.ci(None);
    f.app.merge_alert_retries.now = Some(now);
    assert!(f.relay().is_empty(), "CI pending is not actionable");
    f.app.merge_alert_retries.now = Some(now + chrono::Duration::minutes(30));
    assert!(
        f.relay().is_empty(),
        "the missing-CI fallback never turns pending into a merge demand"
    );
    f.ci(Some("success"));
    assert_eq!(
        f.relay().len(),
        1,
        "pending must not consume the settled relay"
    );
}

/// cas-f767 (GH #2132): a capped check refused for memory pressure records a
/// capacity wait with a 120 s retry and its detached job exits 1. Each exit
/// re-armed the idle relay, paging the supervisor five times in fifteen
/// minutes for one worker. Replays that episode on controlled timestamps.
// app-test #[test]
pub fn cas_f767_recorded_capacity_wait_keeps_the_idle_relay_quiet() {
    use cas_store::SupervisorQueueStore;
    let mut f = Fixture::new();
    f.in_progress();
    f.ci(Some("failure"));
    let cas_dir = f.app.cas_dir.clone();
    let repo = f.repo.path().to_path_buf();
    let log = repo.join("detached.log");
    std::fs::write(&log, "").unwrap();
    let exit = |code: i32, at: chrono::DateTime<Utc>| {
        let run = crate::factory_worker_runs::register(&cas_dir, &repo, &log, at).unwrap().expect("worker run");
        crate::factory_worker_runs::finish(&cas_dir, &run, code, at).unwrap();
    };
    // A long build episode outlives the fixture's 10-minute claim; the
    // worker's heartbeat keeps one lease epoch alive throughout.
    crate::store::open_agent_store(&cas_dir).unwrap().renew_lease("cas-9efb-test", "merge-w", 7200).unwrap();
    // The director clock walks the episode forward from wall time; each
    // retry window stays current for the capacity read.
    let since = Utc::now();
    // Every 2 minutes for 22 minutes: refusal, then the job's EXIT 1.
    for retry in 0..=11 {
        let at = since + chrono::Duration::minutes(2 * retry);
        crate::factory_capacity_wait::record_refusal(&cas_dir, &repo,
            "memory PSI some avg10 19.43% exceeds 10.00%", at).unwrap().expect("wait recorded");
        exit(1, at);
        f.app.merge_alert_retries.now = Some(at);
        assert!(f.relay().is_empty(), "denied exit {retry} is a scheduled capacity retry, not an idle worker");
    }
    // The long wait still escalates once, through capacity reconciliation.
    let mut supervisor = cas_types::Agent::new_with_role("merge-sup".into(), "merge-sup".into(),
        cas_types::AgentRole::Supervisor);
    supervisor.factory_session = crate::store::open_agent_store(&cas_dir).unwrap().get("merge-w").unwrap().factory_session;
    crate::store::open_agent_store(&cas_dir).unwrap().register(&supervisor).unwrap();
    let last = since + chrono::Duration::minutes(22);
    assert_eq!(crate::factory_capacity_wait::reconcile(&cas_dir, None, last).unwrap(), 1, "20-minute wait escalates");
    assert_eq!(crate::store::open_supervisor_queue_store(&cas_dir).unwrap().pending_count("merge-sup").unwrap(), 1);
    assert!(f.relay().is_empty(), "escalation is the capacity notice, not an extra idle page");
    // Once admitted, a real test failure relays.
    crate::factory_capacity_wait::admitted(&cas_dir, &repo).unwrap();
    let failed_at = last + chrono::Duration::minutes(1);
    exit(101, failed_at);
    f.app.merge_alert_retries.now = Some(failed_at);
    let failed = f.relay();
    assert_eq!(failed.len(), 1, "an admitted failing run still relays");
    assert!(failed[0].text.contains("EXIT 101"), "the relay names the failed run: {}", failed[0].text);
}

/// A worker waiting on its own pushed CI is not stalled, even if repeated
/// idle episodes arrive while the task is still in progress.
// app-test #[test]
pub fn cas_74b8_in_progress_worker_waits_on_self_reminder_build_or_ci_cas_e390() {
    let mut f = Fixture::new();
    f.in_progress();
    // Exercise idle/wait recovery, rather than the independent green merge signal.
    f.ci(Some("failure"));
    let now = Utc::now();
    f.app.merge_alert_retries.now = Some(now);
    use cas_store::ReminderStore;
    let reminders = cas_store::SqliteReminderStore::open(&f.app.cas_dir).unwrap();
    reminders.init().unwrap();
    let long = reminders.create_with_scope("merge-w", Some("merge-w"), "check next week",
        cas_store::ReminderTriggerType::Time, Some(now + chrono::Duration::days(7)),
        None, None, 604800, None, Some("merge-w"), true, None).unwrap();
    assert_eq!(f.relay().len(), 1, "an untasked week-long reminder cannot hide a stuck worker");
    reminders.cancel(long, "merge-w").unwrap();
    // The real reminder store is reloaded by the delivery read, not the cached panel.
    let reminder = reminders.create_with_scope("merge-w", Some("merge-w"), "check build",
        cas_store::ReminderTriggerType::Time, Some(now + chrono::Duration::days(7)),
        None, None, 604800, None, Some("merge-w"), false, Some("cas-9efb-test")).unwrap();
    assert!(f.relay().is_empty(), "a pending self-reminder owes the worker its next wake");
    reminders.cancel(reminder, "merge-w").unwrap();

    let short = reminders.create_with_scope("merge-w", Some("merge-w"), "check soon",
        cas_store::ReminderTriggerType::Time, Some(now + chrono::Duration::minutes(3)),
        None, None, 3600, None, Some("merge-w"), false, None).unwrap();
    assert!(f.relay().is_empty(), "an untasked short-horizon wake still suppresses idle");
    reminders.cancel(short, "merge-w").unwrap();

    // Use the same OS lane lock the real runner holds during admission and
    // execution. Its release leaves a file behind, which must not hide idle.
    let lane = crate::factory_worker_check::try_lock_lane(&f.app.cas_dir, f.repo.path()).unwrap().unwrap();
    #[cfg(target_os = "linux")]
    assert!(f.relay().is_empty(), "queued/admitted build owns the worker lane");
    drop(lane);
    // A reminder for an old task and another worker's build are not this wait.
    reminders.create_with_scope("merge-w", Some("merge-w"), "old task",
        cas_store::ReminderTriggerType::Time, Some(Utc::now() + chrono::Duration::minutes(3)),
        None, None, 3600, None, Some("merge-w"), false, Some("cas-old")).unwrap();
    let _other_lane = crate::factory_worker_check::try_lock_lane(&f.app.cas_dir, f.remote.path()).unwrap().unwrap();
    std::fs::write(f.app.cas_dir.join("gh-requests"), "").unwrap();
    let minute = now + chrono::Duration::minutes(1);
    f.app.merge_alert_retries.now = Some(minute);
    let retries = f.app.merge_alert_retry_events_at(minute);
    assert_eq!(retries.len(), 1, "suppressed in-progress wait retains its delivery retry");
    assert!(f.app.revalidate_and_prompt_for_delivery(&retries).1.is_empty(),
        "cas-0ea7: a wait ending a minute after the alert does not repeat it");
    let quiet = now + chrono::Duration::minutes(11);
    f.app.merge_alert_retries.now = Some(quiet);
    let retries = f.app.merge_alert_retry_events_at(quiet);
    assert!(f.app.revalidate_and_prompt_for_delivery(&retries).1.is_empty(),
        "unchanged idle episodes never repeat after a timer or wait expires");
    // A same-SHA rerun is visible when the settled-failure backoff expires.
    let later = now + chrono::Duration::minutes(12);
    f.app.merge_alert_retries.now = Some(later);
    f.ci(None);
    let relays: usize = (0..3).map(|_| f.relay().len()).sum();
    assert_eq!(relays, 0, "pending pushed-tip CI must suppress every idle relay");
    let tip = git(f.repo.path(), &["rev-parse", "HEAD"]);
    let requests = std::fs::read_to_string(f.app.cas_dir.join("gh-requests")).unwrap();
    assert!(requests.contains(&format!("commits/{tip}/check-runs")), "query the pushed tip: {requests}");
    assert!(f.app.delivery_request(std::slice::from_ref(&f.event)).needs_external_lane(),
        "Git and CI reads must stay off the control/read lanes");

    // A local commit with no pushed CI is not covered by the old tip's run.
    std::fs::write(f.repo.path().join("delivery.rs"), "// unpushed follow-up\n").unwrap();
    git(f.repo.path(), &["commit", "-qam", "unpushed follow-up"]);
    assert_eq!(f.relay().len(), 1, "old CI must not hide unpushed work");
    git(f.repo.path(), &["push", "-q", "origin", "factory/merge-w"]);
    assert!(f.relay().is_empty(), "new pushed tip can wait on its own CI");
    std::fs::write(f.app.cas_dir.join("ci.json"), r#"{"check_runs":[]}"#).unwrap();
    assert_eq!(f.relay().len(), 1, "unknown CI must not hide an idle delivery");
    f.ci(Some("success"));
    assert_eq!(f.relay().len(), 1, "settled CI restores the lifecycle alert");

    // cas-0ea7: a changed condition always relays; only an identical repeat is
    // held, and only the worker's latest no-need status for this task holds it.
    let cas_dir = f.app.cas_dir.clone();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let message = |at: chrono::DateTime<Utc>, text: &str| {
        let id = queue.enqueue("merge-w", "test-supervisor", text).unwrap();
        rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap()
            .execute("UPDATE prompt_queue SET created_at = ?1 WHERE id = ?2", rusqlite::params![at.to_rfc3339(), id])
            .unwrap();
    };
    let status = crate::prompt_revalidation::attach_worker_action_envelope(
        "status: in_progress\nneed: nothing. Not blocked; tests rerunning.",
        crate::prompt_revalidation::WorkerActionKind::Status, "merge-w", Some("cas-9efb-test"),
    );
    let at = |minutes| later + chrono::Duration::minutes(minutes);
    message(at(1), &status);
    f.app.merge_alert_retries.now = Some(at(2));
    f.ci(Some("failure"));
    assert_eq!(f.relay().len(), 1, "a changed condition alerts at once, even after a status");
    message(at(6), &status);
    f.app.merge_alert_retries.now = Some(at(13));
    assert!(f.relay().is_empty(), "a no-need status quiets the identical repeat");
    message(at(7), "Blocked: need a supervisor decision on the failing check.");
    assert!(f.relay().is_empty(), "a blocker has its own wake; it does not repeat an unchanged idle episode");
}

#[cfg(target_os = "linux")]
// app-test #[test]
pub fn background_child_suppresses_idle_until_it_finishes() {
    use std::io::{BufRead, BufReader, Write};
    use crate::bounded_process::Command;
    use std::process::{Child, Stdio};

    // Closing stdin releases both reads, kills and reaps only this fixture's
    // child, and lets the fake pane exit even if an assertion panics.
    struct Pane(Child);
    impl Drop for Pane {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.wait();
        }
    }
    let mut f = Fixture::new();
    f.in_progress();
    f.ci(Some("failure"));
    let mut pane = Pane(Command::new("sh")
        .args(["-c", "sleep 60 & child=$!; printf 'ready\\n'; read -r finish; kill \"$child\"; wait \"$child\" 2>/dev/null || :; printf 'idle\\n'; read -r finish"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap());
    let mut output = BufReader::new(pane.0.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    let agents = crate::store::open_agent_store(&f.app.cas_dir).unwrap();
    let mut worker = agents.get("merge-w").unwrap();
    worker.pid = Some(pane.0.id());
    worker.pid_starttime = cas_runtime::process_liveness::read_pid_starttime(pane.0.id());
    agents.update(&worker).unwrap();

    let events = [f.event.clone()];
    let inputs = f.app.delivery_request(&events).read(None);
    assert!(inputs.worker_waits["merge-w"].waiting, "the worker's live child counts as pending work");
    assert!(f.app.revalidate_and_prompt_for_delivery_from(&events, inputs).1.is_empty());

    writeln!(pane.0.stdin.as_mut().unwrap()).unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "idle\n");
    assert_eq!(f.relay().len(), 1, "child completion restores the idle alert");
}

/// Same task/tip liveness relays may arrive from retry jobs rather than the detector.
// app-test #[test]
pub fn cas_74b8_idle_delivery_coalesces_repeats_until_state_changes_cas_e390() {
    let mut f = Fixture::new();
    f.in_progress();
    // Green delivery tips have a one-shot merge signal, not an idle backoff.
    f.ci(Some("failure"));
    let now = Utc::now();
    f.app.merge_alert_retries.now = Some(now);
    assert_eq!(f.relay().len(), 1, "a stuck worker with no pending wake still alerts");
    let log = f.repo.path().join("detached.log");
    std::fs::write(&log, "").unwrap();
    let run = crate::factory_worker_runs::register(&f.app.cas_dir, f.repo.path(), &log, now)
        .unwrap().unwrap();
    crate::factory_worker_runs::bind(&f.app.cas_dir, &run, std::process::id()).unwrap();
    assert!(f.relay().is_empty(), "a registered job needs no lane lock or harness ancestry to suppress idle");
    crate::factory_worker_runs::finish(&f.app.cas_dir, &run, 7, now).unwrap();
    let finished = f.relay();
    assert_eq!(finished.len(), 1, "one completed run starts one new idle episode at the same tip");
    assert!(finished[0].text.contains("EXIT 7") && finished[0].text.contains(log.to_str().unwrap()),
        "the idle relay states which detached job ended: {}", finished[0].text);
    for minutes in [1, 2, 5] {
        f.app.merge_alert_retries.now = Some(now + chrono::Duration::minutes(minutes));
        assert!(f.relay().is_empty(), "identical idle signal must not wake again at minute {minutes}");
    }
    f.app.merge_alert_retries.now = Some(now + chrono::Duration::hours(1));
    assert!(f.relay().is_empty(), "elapsed time is not a new idle episode");
    std::fs::write(f.repo.path().join("delivery.rs"), "// new tip\n").unwrap();
    git(f.repo.path(), &["commit", "-qam", "new tip"]);
    assert_eq!(f.relay().len(), 1, "new tip is a changed idle signal");
    assert!(f.relay().is_empty());
    // Missing worker refs are a stable state, not permission to wake each minute.
    git(f.repo.path(), &["switch", "-q", "--detach", "epic/test"]);
    git(f.repo.path(), &["branch", "-D", "factory/merge-w"]);
    git(f.repo.path(), &["update-ref", "-d", "refs/remotes/origin/factory/merge-w"]);
    assert_eq!(f.relay().len(), 1, "unknown commit still owes one alert");
    for minutes in [1, 2] {
        f.app.merge_alert_retries.now = Some(now + chrono::Duration::hours(1) + chrono::Duration::minutes(minutes));
        assert!(f.relay().is_empty(), "unknown commit must coalesce at minute {minutes}");
    }
    // A failed fresh read has no worker_waits row; it needs the same unknown key.
    let events = vec![f.event.clone()];
    f.app.merge_alert_retries.now = Some(now + chrono::Duration::hours(2));
    assert!(f.app.revalidate_and_prompt_for_delivery_from(&events, DeliveryInputs::failed_for_test()).1.is_empty(), "uncertain rereads never re-arm the same idle episode");
    assert!(f.app.revalidate_and_prompt_for_delivery_from(&events, DeliveryInputs::failed_for_test()).1.is_empty(),
        "failed reads retain first-alert liveness without manufacturing repeated wakes");

}

// app-test #[test]
pub fn cas_9efb_live_target_suppresses_relay_with_origin_prefixed_target() {
    let mut f = Fixture::new();
    let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
    let mut task = store.get("cas-9efb-test").unwrap();
    task.deliverables
        .work_target
        .as_mut()
        .unwrap()
        .target_branch = "origin/epic/test".into();
    store.update(&task).unwrap();
    f.advance_target(true);
    assert!(
        f.relay().is_empty(),
        "target moved after snapshot; origin prefix must not defeat fetch"
    );
}

/// cas-e48d: CI can finish after the integration target has moved, while
/// the worker tip remains unchanged. Exercise the real delivery-read path;
/// only the GitHub response is replaced, using a real bare Git remote.
// app-test #[test]
pub fn cas_3f728_release_uses_original_delivery_and_labels_request_changes() {
    for outcome in [
        "pending",
        "merged",
        "superseded",
        "refs_converged",
        "refs_diverged",
    ] {
        let mut f = Fixture::new();
        if outcome == "pending" {
            std::fs::write(
                f.repo.path().join("second.rs"),
                "// second delivery commit\n",
            )
            .unwrap();
            git(f.repo.path(), &["add", "second.rs"]);
            git(f.repo.path(), &["commit", "-qm", "second delivery commit"]);
            let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
            let mut task = store.get("cas-9efb-test").unwrap();
            task.deliverables.factory_branch_anchor =
                Some(git(f.repo.path(), &["rev-parse", "HEAD"]));
            store.update(&task).unwrap();
        }
        if outcome == "refs_converged" {
            git(
                f.repo.path(),
                &["branch", "-f", "epic/test", "factory/merge-w"],
            );
        }
        let mut prompt = f.relay().pop().expect("settled CI builds a merge signal");
        let tip = git(f.repo.path(), &["rev-parse", "factory/merge-w"]);
        if outcome == "pending" {
            // A partial integration reduces 2 to 1; unrelated prose with 12 must stay intact.
            let parent = git(f.repo.path(), &["rev-parse", "HEAD^"]);
            git(
                f.remote.path(),
                &["update-ref", "refs/heads/epic/test", &parent],
            );
            prompt
                .text
                .insert_str(0, "12 unmerged commit(s) in another delivery.\n");
        }
        if outcome == "merged" {
            f.advance_target(true);
            // The shared worker lane can advance while the old CI signal waits.
            std::fs::write(f.repo.path().join("next-task.rs"), "// next delivery\n").unwrap();
            git(f.repo.path(), &["add", "next-task.rs"]);
            git(f.repo.path(), &["commit", "-qm", "another task"]);
        } else if outcome == "superseded" {
            // The request's store need not be named .cas; Git still lives in its parent.
            let cas_dir = f.repo.path().join("task-state");
            std::fs::rename(&f.app.cas_dir, &cas_dir).unwrap();
            f.app.cas_dir = cas_dir;
            f._env.set("CAS_ROOT", &f.app.cas_dir);
            let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
            let mut task = store.get("cas-9efb-test").unwrap();
            task.deliverables.factory_branch_anchor = Some(tip.clone());
            task.deliverables.decline_factory_branch_anchor();
            task.status = TaskStatus::Open;
            store.update(&task).unwrap();
        }
        if outcome == "refs_converged" {
            // An unpushed local merge was reset; both refs now agree that a merge is needed.
            assert!(prompt.merge_alert.as_ref().unwrap().push_required);
            git(
                f.repo.path(),
                &["branch", "-f", "epic/test", "origin/epic/test"],
            );
        } else if outcome == "refs_diverged" {
            // The local merge just landed, but origin still needs the push.
            assert!(!prompt.merge_alert.as_ref().unwrap().push_required);
            git(
                f.repo.path(),
                &["branch", "-f", "epic/test", "factory/merge-w"],
            );
        }
        let deliver = f
            .app
            .deliverability_request()
            .refresh_merge_prompt(&mut prompt);
        match outcome {
            // pin: the released signal's text is included when an integrated tip is wrongly actionable.
            "merged" => assert!(
                !deliver,
                "already-integrated tip must not borrow the next lane tip: {}",
                prompt.text
            ),
            // cas-3e412: a declined tip's signal is dropped, not relabelled.
            "superseded" => assert!(!deliver, "superseded tip must not be sent: {}", prompt.text),
            "refs_converged" | "refs_diverged" => {
                assert!(deliver, "a pending merge or push still releases");
                let push_required = outcome == "refs_diverged";
                // pin: ref-disagreement must reflect the same live evidence as the action.
                let disagreement = prompt.text.contains("Git ref disagreement detected:");
                // pin: this action applies only while the local merge needs a push.
                let push_action = prompt.text.contains("2. Push required:");
                // pin: the alternative action must ask for the still-outstanding merge.
                let merge_action = prompt.text.contains("2. Merge factory/merge-w into epic/test");
                assert_eq!(
                    (disagreement, push_action, merge_action),
                    (push_required, push_required, !push_required),
                    "{}", prompt.text,
                );
            }
            _ => {
                assert!(deliver, "a genuinely outstanding merge still releases");
                // pin: a live CI-completed signal retains its actionable merge heading.
                assert!(prompt.text.contains("MERGE REQUIRED"));
                // pin: refresh only replaces the complete count, never a suffix of another number.
                assert!(
                    prompt.text.starts_with("12 unmerged commit(s)"),
                    "{}",
                    prompt.text
                );
                assert_eq!(prompt.merge_alert.as_ref().unwrap().unmerged_count, 1);
            }
        }
    }
}

// app-test #[test]
pub fn cas_e48d_target_merged_during_ci_probe_suppresses_relay() {
    let mut f = Fixture::new();
    let tip = git(f.repo.path(), &["rev-parse", "factory/merge-w"]);
    crate::test_paths::warm_stub(
        &f.app.cas_dir.join("gh-fixture"),
        &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/cas\"}}'; else git --git-dir='{}' update-ref refs/heads/epic/test '{}' && cat .cas/ci.json; fi\n",
            f.remote.path().display(),
            tip,
        ),
    );

    let prompts = f.relay();
    assert_eq!(
        git(f.remote.path(), &["rev-parse", "epic/test"]),
        tip,
        "precondition: the merge was pushed while GitHub completed the CI probe"
    );
    assert!(
        prompts.is_empty(),
        "CI completion must not emit a merge demand against the pre-CI target: {prompts:?}"
    );
}

// app-test #[test]
pub fn cas_9efb_relay_dedupes_task_tip_ci_despite_unrelated_target_move() {
    let mut f = Fixture::new();
    assert_eq!(f.relay().len(), 1);
    assert!(f.relay().is_empty());
    f.advance_target(false);
    assert!(
        f.relay().is_empty(),
        "same delivery/CI cannot nag on unrelated epic changes"
    );
    f.ci(Some("failure"));
    // After READY, worktree_merge re-reads CI and refuses a same-SHA red run;
    // the director must stop probing that already-signalled delivery.
    assert!(f.relay().is_empty());
    std::fs::write(f.repo.path().join("delivery.rs"), "// new red delivery\n").unwrap();
    git(f.repo.path(), &["commit", "-qam", "new red delivery"]);
    git(f.repo.path(), &["push", "-q", "origin", "factory/merge-w"]);
    let decision = f.relay();
    assert_eq!(
        decision.len(),
        1,
        "a new red delivery needs one decision"
    );
    assert!(decision[0].text.contains("CI failed"));
    assert!(f.relay().is_empty());
    // A parked failure still needs the slow same-SHA rerun probe; only a
    // successful READY may suppress this tip indefinitely.
    f.app.merge_alert_retries.now = Some(Utc::now() + chrono::Duration::minutes(10));
    f.ci(Some("success"));
    let recovered = f.relay();
    assert_eq!(recovered.len(), 1);
    // pin: this heading is the supervisor's immediate merge trigger.
    assert!(recovered[0].text.contains("READY TO MERGE"));
    assert!(f.relay().is_empty());
}

// app-test #[test]
pub fn cas_9efb_missing_ci_has_one_bounded_unknown_decision() {
    let mut f = Fixture::new();
    let now = Utc::now();
    std::fs::write(f.app.cas_dir.join("ci.json"), "{\"check_runs\":[]}").unwrap();
    f.app.merge_alert_retries.now = Some(now);
    assert!(f.relay().is_empty());
    f.app.merge_alert_retries.now = Some(now + chrono::Duration::minutes(9));
    assert!(f.relay().is_empty());
    f.app.merge_alert_retries.now = Some(now + chrono::Duration::minutes(10));
    let prompts = f.relay();
    assert_eq!(prompts.len(), 1, "missing CI");
    assert!(!prompts[0].is_merge_ready());
    assert!(
        prompts[0].text.contains("CI unknown"),
        "{}",
        prompts[0].text
    );
    assert!(f.relay().is_empty());
    f.ci(Some("success"));
    assert_eq!(f.relay().len(), 1, "later settled CI is a new decision");

    // A supervisor hold wins even over a previously admitted READY receipt.
    let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
    let mut task = store.get("cas-9efb-test").unwrap();
    task.notes.push_str("\n[2026-10-28 17:00] ✅ DECISION Merge held pending review.\n");
    store.update(&task).unwrap();
    let (ready, wait) = merge_alert::read_delivery(
        &std::sync::Arc::new(merge_alert::Probes::default()),
        &f.event,
        &f.app.director_data,
        f.repo.path(),
        now + chrono::Duration::minutes(11),
        "test-supervisor",
    );
    assert!(ready.is_none() && wait.is_none(), "held delivery must not reuse READY");

    drop(f);
    let mut no_code = Fixture::new();
    let store = crate::store::open_task_store_local(&no_code.app.cas_dir).unwrap();
    let mut task = store.get("cas-9efb-test").unwrap();
    task.execution_note = Some("no-code".into());
    store.update(&task).unwrap();
    std::fs::write(no_code.app.cas_dir.join("ci.json"), "{\"check_runs\":[]}").unwrap();
    no_code.app.merge_alert_retries.now = Some(now);
    assert!(no_code.relay().is_empty());
    no_code.app.merge_alert_retries.now = Some(now + chrono::Duration::minutes(10));
    assert!(no_code.relay().is_empty(), "declared no-code work has no missing-CI decision");
}

// app-test #[test]
pub fn cas_33fb_throttled_ci_lookup_is_distinct_from_missing_ci() {
    let f = Fixture::new();
    crate::test_paths::warm_stub(
        &f.app.cas_dir.join("gh-fixture"),
        "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{\"nameWithOwner\":\"acme/cas\"}'; elif [ -e .cas/throttled ]; then echo 'GitHub rate-limit backoff: not sent; Cassy retries GitHub in 90s' >&2; exit 75; else cat .cas/ci.json; fi\n",
    );
    let read = || merge_alert::read_delivery(
        &std::sync::Arc::new(merge_alert::Probes::default()),
        &f.event, &f.app.director_data, f.repo.path(), Utc::now(), "test-supervisor",
    ).0.expect("unknown CI is still a delivery read");
    let throttle = f.app.cas_dir.join("throttled");
    std::fs::write(&throttle, "").unwrap();
    let throttled = read();
    assert_eq!(throttled.ci, "unknown");
    assert!(throttled.lookup_throttled());
    std::fs::remove_file(&throttle).unwrap();
    std::fs::write(f.app.cas_dir.join("ci.json"), "{\"check_runs\":[]}").unwrap();
    let missing = read();
    assert_eq!(missing.ci, "unknown");
    assert!(!missing.lookup_throttled());
}

/// cas-2421 (GH #2051): replay of gabber-studio tip 498b2dae at its alert
/// time. Every test job had been skipped beside a green Vercel preview, so CI
/// was unknown. The decision must name the query it read and what it saw.
// app-test #[test]
pub fn cas_2421_unknown_ci_decision_names_its_query_and_observed_checks() {
    let mut f = Fixture::new();
    let now = Utc::now();
    std::fs::write(f.app.cas_dir.join("ci.json"), r#"{"check_runs":[
        {"id":3,"name":"Vercel Preview Comments","status":"completed","conclusion":"success","app":{"slug":"vercel"}},
        {"id":2,"name":"Backend Test","status":"completed","conclusion":"skipped","app":{"slug":"github-actions"}},
        {"id":1,"name":"Frontend Vitest","status":"completed","conclusion":"skipped","app":{"slug":"github-actions"}}]}"#).unwrap();
    f.app.merge_alert_retries.now = Some(now);
    assert!(f.relay().is_empty());
    f.app.merge_alert_retries.now = Some(now + chrono::Duration::minutes(10));
    let prompts = f.relay();
    assert_eq!(prompts.len(), 1);
    let tip = prompts[0].merge_alert.as_ref().unwrap().factory_tip.clone();
    for source in [format!("repos/acme/cas/commits/{tip}/check-runs"), "Backend Test".into(), "Frontend Vitest".into()] {
        assert!(prompts[0].text.contains(&source), "{source} missing: {}", prompts[0].text);
    }
}

/// cas-0c47 (GH #2273): a repo whose workflows run only on pull_request can
/// never post CI for a factory push, so that unknown is not a decision. A push
/// trigger that covers the branch keeps the bounded alert and its recovery.
// app-test #[test]
pub fn cas_0c47_unknown_ci_alerts_only_when_a_workflow_covers_the_push() {
    let now = Utc::now();
    for (on, covered) in [
        ("pull_request:\n    branches: [develop, staging, main]\n  workflow_dispatch:", false),
        ("push:\n    branches: ['factory/**', '!factory/skip-*']", true),
    ] {
        let mut f = Fixture::new();
        let workflows = f.repo.path().join(".github/workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        std::fs::write(workflows.join("ci.yml"), format!("name: CI\non:\n  {on}\njobs: {{}}\n")).unwrap();
        git(f.repo.path(), &["add", "."]);
        git(f.repo.path(), &["commit", "-qm", "cas-9efb-test workflows"]);
        git(f.repo.path(), &["push", "-q", "origin", "factory/merge-w"]);
        let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
        let mut task = store.get("cas-9efb-test").unwrap();
        task.deliverables.factory_branch_anchor = Some(git(f.repo.path(), &["rev-parse", "HEAD"]));
        store.update(&task).unwrap();
        std::fs::write(f.app.cas_dir.join("ci.json"), "{\"check_runs\":[]}").unwrap();
        f.app.merge_alert_retries.now = Some(now);
        assert!(f.relay().is_empty());
        f.app.merge_alert_retries.now = Some(now + chrono::Duration::minutes(10));
        let prompts = f.relay();
        assert_eq!(prompts.len(), usize::from(covered), "{on}");
        if covered {
            f.ci(Some("success"));
            assert!(f.relay()[0].is_merge_ready(), "covered CI recovers once it posts");
        }
    }
}

// app-test #[test]
pub fn cas_9efb_missing_ci_retries_without_a_new_worker_idle_event() {
    let mut f = Fixture::new();
    let now = Utc::now();
    f.ci(None);
    f.app.merge_alert_retries.now = Some(now);
    assert!(f.relay().is_empty());
    let before_minute = now + chrono::Duration::seconds(59);
    assert!(f.app.merge_alert_retry_events_at(before_minute).is_empty());
    let retries = f
        .app
        .merge_alert_retry_events_at(now + chrono::Duration::minutes(1));
    assert_eq!(
        retries.len(),
        1,
        "the consumed WorkerIdle event must be retried each minute"
    );
    let at_minute = now + chrono::Duration::minutes(1);
    assert!(f.app.merge_alert_retry_events_at(at_minute).is_empty());
    f.ci(Some("success"));
    f.app.merge_alert_retries.now = Some(at_minute);
    let (_, prompts, _) = f.app.revalidate_and_prompt_for_delivery(&retries);
    assert_eq!(prompts.len(), 1);
}

// app-test #[test]
pub fn cas_9efb_missing_ci_retry_survives_an_unchanged_director_snapshot() {
    let mut f = Fixture::new();
    let load = f.app.director_refresh_request().read(None);
    f.app.apply_director_refresh(load).unwrap();
    let now = Utc::now();
    f.ci(None);
    f.app.merge_alert_retries.now = Some(now);
    assert!(f.relay().is_empty());
    f.app.merge_alert_retries.now = Some(now + chrono::Duration::minutes(1));
    let load = f.app.director_refresh_request().read(None);
    let events = f.app.apply_director_refresh(load).unwrap();
    assert!(
        events
            .iter()
            .any(|event| super::merge_alert::task_id(event) == Some("cas-9efb-test"))
    );
    f.ci(Some("success"));
    let (_, prompts, _) = f.app.revalidate_and_prompt_for_delivery(&events);
    assert_eq!(prompts.len(), 1);
}

// app-test #[test]
pub fn cas_9efb_docs_only_and_cancelled_ci_have_terminal_decisions() {
    let mut f = Fixture::new();
    git(f.repo.path(), &["reset", "--hard", "epic/test"]);
    std::fs::write(f.repo.path().join("README.md"), "Documentation delivery\n").unwrap();
    git(f.repo.path(), &["add", "README.md"]);
    git(f.repo.path(), &["commit", "-qm", "docs delivery"]);
    git(f.repo.path(), &["push", "-q", "--force", "origin", "factory/merge-w"]);
    let docs_now = Utc::now();
    std::fs::write(f.app.cas_dir.join("ci.json"), "{\"check_runs\":[]}").unwrap();
    f.app.merge_alert_retries.now = Some(docs_now);
    assert!(f.relay().is_empty());
    f.app.merge_alert_retries.now = Some(docs_now + chrono::Duration::minutes(10));
    assert!(f.relay().is_empty(), "docs-only work has no missing-CI decision");
    // cas-0f70: Markdown compiled into the binary is code, so its missing CI is.
    let docs_tip = git(f.repo.path(), &["rev-parse", "HEAD"]);
    let skill = f.repo.path().join("cas-cli/src/builtins/skills/guide.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(skill, "embedded\n").unwrap();
    git(f.repo.path(), &["add", "cas-cli"]);
    git(f.repo.path(), &["commit", "-qm", "embedded skill"]);
    git(f.repo.path(), &["push", "-q", "origin", "factory/merge-w"]);
    f.app.merge_alert_retries.now = Some(docs_now + chrono::Duration::minutes(11));
    f.relay();
    f.app.merge_alert_retries.now = Some(docs_now + chrono::Duration::minutes(22));
    assert_eq!(f.relay().len(), 1, "an embedded skill with no CI needs a decision");
    git(f.repo.path(), &["reset", "-q", "--hard", &docs_tip]);
    git(f.repo.path(), &["push", "-q", "--force", "origin", "factory/merge-w"]);
    std::fs::write(
        f.app.cas_dir.join("ci.json"),
        serde_json::json!({"check_runs": [{
            "name": "Docs Lint", "status": "completed", "conclusion": "success",
        }]})
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        f.relay().len(),
        1,
        "Docs Lint is sufficient for a docs-only delivery"
    );
    let now = Utc::now();
    f.app.merge_alert_retries.now = Some(now);
    // Same-SHA flips after READY are rechecked by worktree_merge, not by
    // repeated director probes. A new tip starts a new CI observation.
    std::fs::write(f.repo.path().join("README.md"), "Documentation correction\n").unwrap();
    git(f.repo.path(), &["commit", "-qam", "docs correction"]);
    git(f.repo.path(), &["push", "-q", "origin", "factory/merge-w"]);
    f.ci(Some("cancelled"));
    assert!(
        f.relay().is_empty(),
        "cas-5132: cancelled-only CI is superseded/pending, never red"
    );
    let retry_at = now + chrono::Duration::minutes(1);
    let retries = f.app.merge_alert_retry_events_at(retry_at);
    assert_eq!(retries.len(), 1, "cancelled-only CI must still be retried");
    f.app.merge_alert_retries.now = Some(retry_at);
    f.ci(Some("failure"));
    let (_, failed, _) = f.app.revalidate_and_prompt_for_delivery(&retries);
    assert_eq!(failed.len(), 1, "the later real failure needs a decision");
    assert!(!failed[0].is_merge_ready());
    assert!(failed[0].text.contains("CI failed"));
    assert!(f.relay().is_empty());
}

// app-test #[test]
pub fn cas_9efb_unknown_or_partly_pending_ci_defers_without_consuming_decision() {
    let mut f = Fixture::new();
    let ci_file = f.app.cas_dir.join("ci.json");
    std::fs::write(&ci_file, "{\"check_runs\":[]}").unwrap();
    assert!(f.relay().is_empty());
    f.ci(Some("failure"));
    let mut ci: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&ci_file).unwrap()).unwrap();
    ci["check_runs"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "name": "Docs Lint", "status": "in_progress", "conclusion": null,
        }));
    std::fs::write(&ci_file, ci.to_string()).unwrap();
    assert!(
        f.relay().is_empty(),
        "a red check cannot bypass unfinished CI"
    );
    f.ci(Some("failure"));
    assert_eq!(f.relay().len(), 1);
}

// app-test #[test]
pub fn cas_65e8_active_target_fetch_failure_retries_without_ci_backoff() {
    let mut f = Fixture::new();
    f.in_progress();
    // Hide only the target ref: the source fetch and green CI still succeed.
    // This is a real upload-pack failure, not a mocked reader return value.
    git(f.remote.path(), &["config", "uploadpack.hideRefs", "refs/heads/epic/test"]);
    let deferred = f.relay();
    assert!(deferred.iter().all(|prompt| prompt.merge_alert.is_none()));
    git(f.remote.path(), &["config", "--unset", "uploadpack.hideRefs"]);
    let recovered = f.relay();
    assert_eq!(recovered.len(), 1);
    assert!(recovered[0].merge_alert.is_some());
    assert!(f.relay().is_empty());
}

// app-test #[test]
pub fn cas_9efb_failed_target_fetch_defers_cached_positive_evidence() {
    let mut f = Fixture::new();
    let remote = f.remote.path().to_path_buf();
    let missing = f.repo.path().join("missing-remote");
    f.reroute_origin(&remote, &missing);
    assert!(
        f.relay().is_empty(),
        "failed fetch cannot call cached origin live"
    );
    f.reroute_origin(&missing, &remote);
    let mut recovered = f.relay();
    assert_eq!(
        recovered.len(),
        1,
        "a recovered probe still owes its first decision"
    );
    f.reroute_origin(&remote, &missing);
    assert!(
        !f.app.refresh_prompt_for_delivery(&mut recovered[0]),
        "a late failed fetch must defer transport too"
    );
}

// app-test #[test]
pub fn cas_9efb_parked_branch_and_new_delivery_tip_use_their_own_ci() {
    let mut f = Fixture::new();
    let branch = "factory/merge-w-cas-9efb-test";
    git(f.repo.path(), &["branch", branch]);
    git(
        f.repo.path(),
        &["update-ref", "refs/heads/factory/merge-w", "epic/test"],
    );
    let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
    let mut task = store.get("cas-9efb-test").unwrap();
    task.deliverables.parked_branch = Some(branch.into());
    store.update(&task).unwrap();
    let first = f.relay();
    assert_eq!(first.len(), 1);
    assert!(first[0].text.contains(branch), "{}", first[0].text);
    git(f.repo.path(), &["switch", "-q", branch]);
    std::fs::write(f.repo.path().join("delivery.rs"), "// correction\n").unwrap();
    git(f.repo.path(), &["commit", "-qam", "correct delivery"]);
    let tip = git(f.repo.path(), &["rev-parse", branch]);
    assert_eq!(f.relay().len(), 1, "new delivery deserves a decision");
    assert!(f.relay().is_empty());
    let queries = std::fs::read_to_string(f.app.cas_dir.join("gh-requests")).unwrap();
    assert!(
        queries.contains(&format!("repos/acme/cas/commits/{tip}/check-runs")),
        "{queries}"
    );
}

/// cas-c926: the merge-alert retry re-emits a remembered WorkerIdle every
/// minute without passing the detector's hold gate, so a held worker with a
/// parked delivery kept producing idle/liveness relays until release.
// app-test #[test]
pub fn cas_c926_held_worker_gets_no_merge_retry_relay_until_release() {
    let mut f = Fixture::new();
    let now = Utc::now();
    f.ci(None);
    f.app.merge_alert_retries.now = Some(now);
    assert!(f.relay().is_empty(), "pending CI is remembered for retry");
    f.app.event_detector.mark_worker_hold("merge-w");
    f.ci(Some("success"));
    let minute = now + chrono::Duration::minutes(1);
    f.app.merge_alert_retries.now = Some(minute);
    let retries = f.app.merge_alert_retry_events_at(minute);
    let (events, prompts, _) = f.app.revalidate_and_prompt_for_delivery(&retries);
    assert!(
        events.is_empty() && prompts.is_empty(),
        "a held worker gets no relay: {prompts:?}"
    );
    f.app.event_detector.clear_worker_hold("merge-w");
    // Release restores the merge relay.
    let (_, prompts, _) = f.app.revalidate_and_prompt_for_delivery(&retries);
    assert_eq!(prompts.len(), 1);
}

/// cas-fcd5b (GH #1693): the supervisor ran clear_context on a worker with a
/// parked delivery, and every retry minute re-sent its idle relay until the
/// replacement registered. A recycle in flight is not an idle worker.
// app-test #[test]
pub fn cas_fcd5b_recycling_worker_gets_no_idle_relay_until_it_registers() {
    let mut f = Fixture::new();
    let now = Utc::now();
    f.ci(None);
    f.app.merge_alert_retries.now = Some(now);
    assert!(f.relay().is_empty(), "pending CI is remembered for retry");
    let spawns = crate::store::open_spawn_queue_store(&f.app.cas_dir).unwrap();
    let recycle = spawns.enqueue_recycle("merge-w", None, None).unwrap();
    f.ci(Some("success"));
    let minute = now + chrono::Duration::minutes(1);
    f.app.merge_alert_retries.now = Some(minute);
    let retries = f.app.merge_alert_retry_events_at(minute);
    let (events, prompts, _) = f.app.revalidate_and_prompt_for_delivery(&retries);
    assert!(events.is_empty() && prompts.is_empty(), "a recycling worker gets no relay: {prompts:?}");
    spawns.record_spawn_state(recycle, cas_store::SpawnLifecycleState::Registered, Some("merge-w"), None).unwrap();
    let (_, prompts, _) = f.app.revalidate_and_prompt_for_delivery(&retries);
    assert_eq!(prompts.len(), 1, "the registered worker's delivery relays again");
}

/// cas-43d2: a lane parked at a declined tip settles instead of costing a
/// fetch and a GitHub lookup on every retry until the worker commits.
// app-test #[test]
pub fn cas_43d2_declined_tip_settles_until_the_worker_commits() {
    let mut f = Fixture::new();
    f.in_progress();
    let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
    let mut task = store.get("cas-9efb-test").unwrap();
    let tip = git(f.repo.path(), &["rev-parse", "factory/merge-w"]);
    task.deliverables.declined_factory_branch_anchors = Some(vec![tip]);
    store.update(&task).unwrap();
    let trace = f.app.cas_dir.join("git-trace.log");
    f._env.set("GIT_TRACE", &trace);
    let probes = |f: &Fixture| {
        let fetches = std::fs::read_to_string(&trace).unwrap_or_default().lines()
            .filter(|line| line.contains("built-in: git fetch ")).count();
        fetches + std::fs::read_to_string(f.app.cas_dir.join("gh-requests")).unwrap_or_default().lines().count()
    };
    assert!(f.relay().iter().all(|prompt| prompt.merge_alert.is_none()));
    let settled = probes(&f);
    assert!(f.relay().iter().all(|prompt| prompt.merge_alert.is_none()));
    assert_eq!(probes(&f), settled, "a declined tip is not re-read");
    std::fs::write(f.repo.path().join("delivery.rs"), "// corrected\n").unwrap();
    git(f.repo.path(), &["commit", "-qam", "cas-9efb-test correction"]);
    git(f.repo.path(), &["push", "-q", "origin", "factory/merge-w"]);
    f.mark_ready("cas-9efb-test");
    f.relay();
    assert!(probes(&f) > settled, "a new commit is read again");
}

/// cas-16e1: a refused pushed-tip check is re-read on the slow retry timer,
/// because the refusal can rest on state the read fingerprint does not watch.
// app-test #[test]
pub fn cas_16e1_not_ready_lane_is_reread_after_the_settled_retry() {
    let mut f = Fixture::new();
    f.in_progress();
    // Only origin carries the lane, so the worker's own branch lacks the tip.
    git(f.repo.path(), &["switch", "-q", "epic/test"]);
    git(f.repo.path(), &["branch", "-D", "factory/merge-w"]);
    let trace = f.app.cas_dir.join("git-trace.log");
    f._env.set("GIT_TRACE", &trace);
    let probes = |f: &Fixture| {
        let fetches = std::fs::read_to_string(&trace).unwrap_or_default().lines()
            .filter(|line| line.contains("built-in: git fetch ")).count();
        fetches + std::fs::read_to_string(f.app.cas_dir.join("gh-requests")).unwrap_or_default().lines().count()
    };
    let now = Utc::now();
    f.app.merge_alert_retries.now = Some(now);
    f.relay();
    let settled = probes(&f);
    assert!(settled > 0);
    f.app.merge_alert_retries.now = Some(now + chrono::Duration::minutes(5));
    f.relay();
    assert_eq!(probes(&f), settled);
    f.app.merge_alert_retries.now = Some(now + chrono::Duration::minutes(11));
    f.relay();
    assert!(probes(&f) > settled);
}

// app-test #[test]
pub fn unmet_phase_suppresses_cached_and_queued_merge_prompts() {
    let mut f = Fixture::new();
    let mut ready = f.relay().pop().expect("green parked delivery is actionable");
    let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
    let mut phase = Task::new("cas-reader-phase".into(), "Reader phase".into());
    phase.task_type = cas_types::TaskType::Epic;
    store.add(&phase).unwrap();
    store.add_dependency(&cas_types::Dependency {
        from_id: "cas-9efb-test".into(), to_id: phase.id.clone(),
        dep_type: cas_types::DependencyType::Blocks,
        created_at: chrono::Utc::now(), created_by: None,
    }).unwrap();
    crate::phase_outcome::record_note(&f.app.cas_dir, store.as_ref(), &phase.id, "outcome_target", r#"{"stability":{"min":95}}"#).unwrap();
    crate::phase_outcome::record_note(&f.app.cas_dir, store.as_ref(), &phase.id, "outcome_receipt", &crate::model_eval::fixture_receipt(&f.app.cas_dir, &phase.id, serde_json::json!({"stability":{"min":95}}), serde_json::json!({"stability": 72.7})).to_string()).unwrap();
    assert!(f.relay().is_empty(), "a cached READY receipt cannot bypass a new outcome miss");
    assert!(!crate::factory::director::refresh_ci_merge_signal(
        &mut ready, &f.app.director_data, &f.app.cas_dir, f.repo.path()));
    let envelope: crate::prompt_revalidation::MergeRequestEnvelope = serde_json::from_value(serde_json::json!({
        "task_id":"cas-9efb-test", "branch_tip":git(f.repo.path(), &["rev-parse","HEAD"]),
        "target_branch":"epic/test", "target_branch_tip":git(f.repo.path(), &["rev-parse","origin/epic/test"]),
    })).unwrap();
    let queue = crate::store::open_prompt_queue_store(&f.app.cas_dir).unwrap();
    let text = crate::prompt_revalidation::attach_merge_request_envelope("merge delivered work", &envelope);
    let row_id = queue.enqueue("merge-w", "supervisor", &text).unwrap();
    let row = queue.peek_all(10).unwrap().into_iter().find(|r| r.id == row_id).unwrap();
    let facts = crate::factory::daemon::runtime::queue_and_events::read_row_facts(
        &f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &row);
    assert!(facts.outcome_hold.unwrap().contains("72.7"));
    crate::phase_outcome::record_note(&f.app.cas_dir, store.as_ref(), &phase.id, "outcome_receipt", &crate::model_eval::fixture_receipt(&f.app.cas_dir, &phase.id, serde_json::json!({"stability":{"min":95}}), serde_json::json!({"stability": 99})).to_string()).unwrap();
    let facts = crate::factory::daemon::runtime::queue_and_events::read_row_facts(
        &f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &row);
    assert!(facts.outcome_hold.is_none());
    assert!(crate::factory::director::refresh_ci_merge_signal(
        &mut ready, &f.app.director_data, &f.app.cas_dir, f.repo.path()));
}

// app-test #[test]
pub fn project_hold_generates_no_ready_backlog_and_next_event_alerts_once() {
    let mut f = Fixture::new();
    let hold = f.app.cas_dir.join(cas_store::project_hold::STATE_FILE);
    std::fs::create_dir_all(hold.parent().unwrap()).unwrap();
    std::fs::write(&hold, serde_json::json!({
        "active": {"reason": "Review plan", "operator": "fixture", "set_at": "2026-11-03T14:00:00Z"},
        "history": []
    }).to_string()).unwrap();
    assert!(f.relay().is_empty(), "a held event must not generate READY to enqueue");
    assert!(f.relay().is_empty(), "repeated held events cannot accumulate a backlog");
    std::fs::remove_file(hold).unwrap();
    // Lifting the hold alone creates no event or queued prompt.
    let (_, prompts, _) = f.app.revalidate_and_prompt_for_delivery(&[]);
    assert!(prompts.is_empty());
    let prompts = f.relay();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].is_merge_ready());
    assert!(f.relay().is_empty(), "the decision is delivered only once");
}

// app-test #[test]
pub fn remote_crown_gets_one_ready_wake_for_the_green_delivery() {
    let mut f = Fixture::new();
    git(f.repo.path(), &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/epic/test"]);
    let root = f.app.cas_dir.clone();
    let sender = cas_types::Agent::new_with_role("local-supervisor".into(), f.app.supervisor_name.clone(), cas_types::AgentRole::Supervisor);
    crate::store::open_agent_store(&root).unwrap().register(&sender).unwrap();
    let now = Utc::now();
    let holder = crate::cloud::crown::Holder {
        agent_id: "remote-holder".into(), name: "remote-holder".into(), machine: "peer".into(),
        renewed_at: now, expires_at: now + chrono::Duration::minutes(5), epoch: 1, renewal_count: 0,
    };
    let project = crate::cloud::resolve_canonical_id(&root).unwrap();
    crate::cloud::crown::record(&root, &project, &holder, now).unwrap();
    let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let count = || db.query_row("SELECT count(*) FROM peer_message_outbox", [], |row| row.get::<_, i64>(0)).unwrap();
    f.ci(None);
    assert!(f.relay().is_empty());
    assert_eq!(count(), 0);
    f.ci(Some("success"));
    assert!(f.relay().is_empty());
    assert!(f.relay().is_empty());
    assert_eq!(count(), 1);
    let payload: String = db.query_row("SELECT payload FROM peer_message_outbox", [], |row| row.get(0)).unwrap();
    let message: crate::cloud::peer_mailbox::PeerSend = serde_json::from_str(&payload).unwrap();
    assert_eq!(message.recipient_agent_id, holder.agent_id);
    assert_eq!(message.sender_agent_id, sender.id);
    assert_eq!(message.project_id, project);
    assert_eq!(crate::cloud::peer_mailbox::split_message_intent(&message.body).0, Some(crate::cloud::peer_mailbox::PeerMessageKind::Ready));

    // cas-25ad: while the holder is live this supervisor's crown tick leaves
    // it the crown. Once its presence lapses, the tick takes the crown, and
    // the green delivery wakes this supervisor to merge it, not the holder.
    use crate::cloud::crown::{Standing, Supervisor, observe, test_cloud};
    crate::cloud::CloudConfig { endpoint: "http://127.0.0.1:9".into(), token: Some("token".into()), ..Default::default() }
        .save_to_cas_dir(&root)
        .unwrap();
    test_cloud::occupy(&root, Supervisor { agent_id: holder.agent_id.clone(), name: holder.name.clone(), machine: holder.machine.clone() });
    assert!(matches!(observe(&root, &sender.id), Some(Standing::Other(held)) if held.agent_id == holder.agent_id));
    assert!(f.relay().is_empty(), "a live holder still gets the merge");
    test_cloud::depart(&root);
    assert!(matches!(observe(&root, &sender.id), Some(Standing::Taken(taker, _)) if taker.agent_id == sender.id));
    let prompts = f.relay();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].is_merge_ready());
    assert_eq!(count(), 1, "nothing more goes to the departed holder");

    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let store = crate::store::open_task_store_local(&root).unwrap();
    let queued = crate::factory::daemon::runtime::delivery::enqueue_merge_ready_prompt(&root, "crown-session", &prompts[0]).unwrap().expect("crown holder merge prompt must enqueue");
    let row = queue.queued_prompt(queued).unwrap().unwrap();
    let ready = || crate::factory::daemon::runtime::queue_and_events::read_row_facts(
        &root, queue.as_ref(), Some(store.as_ref()), &[], &row).director_ready;
    assert!(!matches!(ready(), Some(Ok(None))), "the crown's holder keeps its queued merge");
    let next = crate::cloud::crown::Holder { agent_id: "next-holder".into(), name: "next-holder".into(), epoch: 2, ..holder.clone() };
    crate::cloud::crown::record(&root, &project, &next, Utc::now()).unwrap();
    assert!(matches!(ready(), Some(Ok(None))), "a queued merge is withdrawn once another supervisor holds the crown");
}

/// cas-d49a: a merged delivery whose detached job exited woke the supervisor
/// about every 15 s. Reads that lost the worker row alternated with complete
/// ones, each looked new, and the relay quoted the park's stale MERGE REQUIRED.
// app-test #[test]
pub fn cas_d49a_merged_delivery_with_exited_job_wakes_once_across_lost_reads_and_restart() {
    use cas_store::EventStore;
    let mut f = Fixture::new();
    f.in_progress();
    f.advance_target(true);
    cas_store::SqliteEventStore::open(&f.app.cas_dir).unwrap().record(
        &cas_types::Event::new(
            cas_types::EventType::WorkerVerificationBlocked, cas_types::EventEntityType::Agent,
            "merge-w", "task close rejected: cas-9efb-test MERGE REQUIRED".to_string(),
        ).with_session("merge-w".to_string()).with_metadata(serde_json::json!({
            "task_id": "cas-9efb-test", "close_rejected": true, "reason": "MERGE REQUIRED",
        })),
    ).unwrap();
    let now = Utc::now();
    f.app.merge_alert_retries.now = Some(now);
    let log = f.repo.path().join("detached.log");
    std::fs::write(&log, "").unwrap();
    let run = crate::factory_worker_runs::register(&f.app.cas_dir, f.repo.path(), &log, now)
        .unwrap().unwrap();
    crate::factory_worker_runs::bind(&f.app.cas_dir, &run, std::process::id()).unwrap();
    crate::factory_worker_runs::finish(&f.app.cas_dir, &run, 0, now).unwrap();

    let first = f.relay();
    assert_eq!(first.len(), 1, "one idle wake for the merged delivery");
    assert!(first[0].text.contains("Detached job"), "the exit is reported: {}", first[0].text);
    assert!(!first[0].text.contains("MERGE REQUIRED"),
        "an in-progress task's close gate is no longer the park's MERGE REQUIRED: {}", first[0].text);
    let events = vec![f.event.clone()];
    for round in 0..3 {
        let mut lost = f.app.delivery_request(&events).read(None);
        lost.worker_waits.clear();
        assert!(f.app.revalidate_and_prompt_for_delivery_from(&events, lost).1.is_empty(),
            "a read without the worker's row is not a new episode (round {round})");
        assert!(f.relay().is_empty(), "the complete read matches the admitted episode (round {round})");
    }
    f.app.merge_alert_retries = Default::default();
    f.app.merge_alert_retries.now = Some(now);
    assert!(f.relay().is_empty(), "a daemon restart keeps the admitted episode");

    std::fs::write(f.repo.path().join("delivery.rs"), "// new tip\n").unwrap();
    git(f.repo.path(), &["commit", "-qam", "cas-9efb-test new tip"]);
    let next = f.relay();
    assert_eq!(next.len(), 1, "a new tip is a new episode");
    assert!(!next[0].text.contains("Detached job"), "the same exit is reported once: {}", next[0].text);
}

/// cas-3d12: real store + Git replay of WorkerIdle READY TO MERGE alerts
/// targeting `main`. When a verification dispatch (active/queued_on_verdict or
/// rejected) or an in-flight `worktree_merge` receipt exists, both parked and
/// active-ready relays — plus `refresh_ci_merge_signal` on an already-queued
/// prompt — report the live state, point to `factory action=worktree_merge`,
/// and emit no `gh pr create` or `gh pr merge` instruction.
// app-test #[test]
pub fn cas_3d12_ready_to_merge_relay_uses_live_dispatch_and_pipeline_state_on_main() {
    fn backtick_commands(text: &str) -> Vec<Vec<&str>> {
        text.split('`')
            .skip(1)
            .step_by(2)
            .map(|cmd| cmd.split_whitespace().collect())
            .collect()
    }
    let has_gh_pr_op = |text: &str, op: &str| {
        backtick_commands(text)
            .iter()
            .any(|words| matches!(words.as_slice(), ["gh", "pr", sub, ..] if *sub == op))
    };
    let has_worktree_merge = |text: &str| {
        backtick_commands(text)
            .iter()
            .any(|words| words.contains(&"action=worktree_merge"))
    };
    let setup_main_fixture = || {
        let f = Fixture::new();
        git(f.repo.path(), &["branch", "main", "epic/test"]);
        git(f.repo.path(), &["push", "-q", "origin", "main"]);
        let tasks = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
        let mut task = tasks.get("cas-9efb-test").unwrap();
        task.deliverables.work_target.as_mut().unwrap().target_branch = "main".into();
        tasks.update(&task).unwrap();
        let agents = crate::store::open_agent_store(&f.app.cas_dir).unwrap();
        let mut supervisor = cas_types::Agent::new_with_role(
            "sup-3d12".into(),
            f.app.supervisor_name.clone(),
            cas_types::AgentRole::Supervisor,
        );
        supervisor.status = cas_types::AgentStatus::Active;
        agents.register(&supervisor).unwrap();
        f
    };

    // 1. Parked delivery with active verification dispatch + queued_on_verdict marker.
    {
        let mut f = setup_main_fixture();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &f.app.cas_dir,
            "cas-9efb-test",
            "sup-3d12",
            "sup-3d12",
            &cas_types::VerificationProofBoundary::task(),
            Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        let queued = f.app.cas_dir.join("verification-queued-merges");
        std::fs::create_dir_all(&queued).unwrap();
        std::fs::write(queued.join(&dispatch.id), b"").unwrap();

        let prompts = f.relay();
        assert!(
            prompts.iter().all(|prompt| !prompt.is_merge_ready()),
            "cas-bf5ff: queued_on_verdict merge in flight suppresses READY TO MERGE: {prompts:?}"
        );

        std::fs::remove_file(queued.join(&dispatch.id)).unwrap();
        let prompts = f.relay();
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert!(prompts[0].is_merge_ready());
        let text = &prompts[0].text;
        assert!(text.contains("pending"), "{text}");
        assert!(text.contains(&dispatch.id), "{text}");
        assert!(has_worktree_merge(text), "{text}");
        assert!(!has_gh_pr_op(text, "create") && !has_gh_pr_op(text, "merge"), "{text}");
    }

    // 2. Parked delivery whose verifier already rejected the dispatch (cas-89f0).
    {
        let mut f = setup_main_fixture();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &f.app.cas_dir,
            "cas-9efb-test",
            "sup-3d12",
            "sup-3d12",
            &cas_types::VerificationProofBoundary::task(),
            Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        let mut verdict =
            cas_types::Verification::new("ver-3d12-rej".into(), "cas-9efb-test".into());
        verdict.status = cas_types::VerificationStatus::Rejected;
        verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
        verdict.agent_id = Some("sup-3d12".into());
        verdict.issuer_agent_id = Some("sup-3d12".into());
        verdict.dispatch_id = Some(dispatch.id.clone());
        let conn = cas_store::shared_db::shared_connection(&f.app.cas_dir.join("cas.db")).unwrap();
        let mut guard = conn.lock().unwrap();
        let tx = guard.transaction().unwrap();
        cas_store::add_verification_with_conn(&tx, &verdict).unwrap();
        assert!(
            cas_store::resolve_verification_dispatch_with_conn(
                &tx,
                &dispatch.id,
                "sup-3d12",
                None,
                true,
            )
            .unwrap()
            .is_some()
        );
        tx.commit().unwrap();
        drop(guard);

        let prompts = f.relay();
        assert_eq!(prompts.len(), 1, "{prompts:?}");
        assert!(prompts[0].is_merge_ready());
        let text = &prompts[0].text;
        assert!(text.contains("rejected"), "{text}");
        assert!(text.contains(&dispatch.id), "{text}");
        assert!(has_worktree_merge(text), "{text}");
        assert!(!has_gh_pr_op(text, "create") && !has_gh_pr_op(text, "merge"), "{text}");
    }

    // 3. Active worker-declared-ready delivery (ready_prompt) with an in-flight
    //    `worktree_merge` preparing receipt (live PID) — no dispatch row yet;
    //    and clearing that receipt (dead PID) on the same tip restores the PR route.
    {
        let mut f = setup_main_fixture();
        f.in_progress();
        let receipts = f.app.cas_dir.join("merge-receipts");
        std::fs::create_dir_all(&receipts).unwrap();
        let receipt_path = receipts.join("191bec72-0000-0000-0000-000000000000.json");
        std::fs::write(
            &receipt_path,
            serde_json::json!({
                "receipt_id": "191bec72-0000-0000-0000-000000000000",
                "task_id": "cas-9efb-test",
                "source": "merge-w",
                "process_id": std::process::id(),
                "state": "preparing",
                "mutation_outcome": "IN_PROGRESS"
            })
            .to_string(),
        )
        .unwrap();

        assert!(
            f.relay().iter().all(|prompt| !prompt.is_merge_ready()),
            "cas-bf5ff: live preparing merge receipt suppresses READY TO MERGE"
        );

        std::fs::write(
            &receipt_path,
            serde_json::json!({
                "receipt_id": "191bec72-0000-0000-0000-000000000000",
                "task_id": "cas-9efb-test",
                "source": "merge-w",
                "process_id": u32::MAX,
                "state": "preparing",
                "mutation_outcome": "IN_PROGRESS"
            })
            .to_string(),
        )
        .unwrap();
        let mut prompt = f
            .relay()
            .into_iter()
            .find(|prompt| prompt.is_merge_ready())
            .expect("dead-PID receipt must restore READY TO MERGE");
        assert!(f.app.refresh_prompt_for_delivery(&mut prompt));
        assert!(!prompt.text.contains("191bec72"), "{}", prompt.text);
        assert!(!has_worktree_merge(&prompt.text), "{}", prompt.text);
        assert!(has_gh_pr_op(&prompt.text, "create"), "{}", prompt.text);
        assert!(has_gh_pr_op(&prompt.text, "merge"), "{}", prompt.text);
    }

    // 4. Stale receipt non-resurrection + None -> Some -> None refresh cycle:
    //    park on AAA with a queued_on_verdict receipt (plus dead-PID preparing
    //    and non-automatic held ci_pending receipts), invalidate dispatch and
    //    re-park on BBB. None of the stale receipts may resurrect MergeInFlight.
    //    Then open a live dispatch on BBB (None -> Some strips gh pr), then
    //    invalidate it without replacement on the same tip (Some -> None strips
    //    stale pipeline lines and restores the live target PR route).
    {
        let mut f = setup_main_fixture();
        let stale = cas_store::create_verification_dispatch_bound(
            &f.app.cas_dir,
            "cas-9efb-test",
            "sup-3d12",
            "sup-3d12",
            &cas_types::VerificationProofBoundary::task(),
            Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        let receipts = f.app.cas_dir.join("merge-receipts");
        std::fs::create_dir_all(&receipts).unwrap();
        for (name, body) in [
            (
                "00000001-0000-0000-0000-000000000000.json",
                serde_json::json!({
                    "receipt_id": "00000001-0000-0000-0000-000000000000",
                    "task_id": "cas-9efb-test",
                    "source": "merge-w",
                    "process_id": u32::MAX,
                    "state": "preparing",
                    "mutation_outcome": "IN_PROGRESS"
                }),
            ),
            (
                "00000002-0000-0000-0000-000000000000.json",
                serde_json::json!({
                    "receipt_id": "00000002-0000-0000-0000-000000000000",
                    "task_id": "cas-9efb-test",
                    "source": "merge-w",
                    "process_id": std::process::id(),
                    "state": "held",
                    "mutation_outcome": "NOT_COMMITTED",
                    "result": { "error": { "data": { "reason": "ci_pending" } } }
                }),
            ),
            (
                "00000003-0000-0000-0000-000000000000.json",
                serde_json::json!({
                    "receipt_id": "00000003-0000-0000-0000-000000000000",
                    "task_id": "cas-9efb-test",
                    "source": "merge-w",
                    "process_id": std::process::id(),
                    "state": "queued_on_verdict",
                    "mutation_outcome": "NOT_COMMITTED"
                }),
            ),
        ] {
            std::fs::write(receipts.join(name), body.to_string()).unwrap();
        }
        cas_store::invalidate_verification_dispatch_for_proof_drift(&f.app.cas_dir, &stale.id)
            .unwrap();
        assert_eq!(
            cas_store::get_verification_dispatch(&f.app.cas_dir, &stale.id)
                .unwrap()
                .state,
            cas_types::VerificationDispatchState::Invalidated
        );
        // Re-park on a repaired commit BBB.
        std::fs::write(f.repo.path().join("delivery.rs"), "// repaired BBB\n").unwrap();
        git(f.repo.path(), &["commit", "-qam", "cas-9efb-test repair BBB"]);
        git(f.repo.path(), &["push", "-q", "origin", "factory/merge-w"]);
        let bbb = git(f.repo.path(), &["rev-parse", "HEAD"]);
        let tasks = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
        let mut task = tasks.get("cas-9efb-test").unwrap();
        task.deliverables.factory_branch_anchor = Some(bbb);
        tasks.update(&task).unwrap();

        let mut prompt = f
            .relay()
            .pop()
            .expect("stale queued_on_verdict receipt after invalidation/re-park must not suppress PR route");
        assert!(!prompt.text.contains("queued_on_verdict"), "{}", prompt.text);
        assert!(!prompt.text.contains("ci_pending"), "{}", prompt.text);
        assert!(!prompt.text.contains("00000003"), "{}", prompt.text);
        assert!(!has_worktree_merge(&prompt.text), "{}", prompt.text);
        assert!(has_gh_pr_op(&prompt.text, "create"), "{}", prompt.text);
        assert!(has_gh_pr_op(&prompt.text, "merge"), "{}", prompt.text);

        // None -> Some: a fresh dispatch opens on BBB before release.
        let live = cas_store::create_verification_dispatch_bound(
            &f.app.cas_dir,
            "cas-9efb-test",
            "sup-3d12",
            "sup-3d12",
            &cas_types::VerificationProofBoundary::task(),
            Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        assert!(f.app.refresh_prompt_for_delivery(&mut prompt));
        assert!(prompt.text.contains(&live.id), "{}", prompt.text);
        assert!(prompt.text.contains("pending"), "{}", prompt.text);
        assert!(has_worktree_merge(&prompt.text), "{}", prompt.text);
        assert!(
            !has_gh_pr_op(&prompt.text, "create") && !has_gh_pr_op(&prompt.text, "merge"),
            "{}",
            prompt.text
        );

        // Some -> None: dispatch is invalidated without replacement on the same tip.
        cas_store::invalidate_verification_dispatch_for_proof_drift(&f.app.cas_dir, &live.id)
            .unwrap();
        assert!(f.app.refresh_prompt_for_delivery(&mut prompt));
        assert!(!prompt.text.contains(&live.id), "{}", prompt.text);
        assert!(
            !prompt.text.lines().any(|line| line.starts_with("Merge pipeline")),
            "{}",
            prompt.text
        );
        assert!(!has_worktree_merge(&prompt.text), "{}", prompt.text);
        assert!(has_gh_pr_op(&prompt.text, "create"), "{}", prompt.text);
        assert!(has_gh_pr_op(&prompt.text, "merge"), "{}", prompt.text);
    }

    // 5. Held merge receipts: camelCase CallToolResult `structuredContent`
    //    `delivery_pr_merge_queued` is reported only while `delivery_pr_number`
    //    is present, and `candidate_preparation_pending` requires a live PID.
    {
        let mut f = setup_main_fixture();
        let receipts = f.app.cas_dir.join("merge-receipts");
        std::fs::create_dir_all(&receipts).unwrap();
        let pr_receipt = receipts.join("42424242-0000-0000-0000-000000000000.json");
        std::fs::write(
            &pr_receipt,
            serde_json::json!({
                "receipt_id": "42424242-0000-0000-0000-000000000000",
                "task_id": "cas-9efb-test",
                "source": "merge-w",
                "process_id": u32::MAX,
                "state": "held",
                "mutation_outcome": "NOT_COMMITTED",
                "result": {
                    "ok": {
                        "structuredContent": {
                            "reason": "delivery_pr_merge_queued"
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        // Without delivery_pr_number, the receipt is ignored.
        let mut prompt = f
            .relay()
            .pop()
            .expect("held delivery_pr_merge_queued without PR number keeps PR route");
        assert!(!prompt.text.contains("delivery_pr_merge_queued"), "{}", prompt.text);
        assert!(has_gh_pr_op(&prompt.text, "create"), "{}", prompt.text);
        assert!(has_gh_pr_op(&prompt.text, "merge"), "{}", prompt.text);

        let tasks = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
        let mut task = tasks.get("cas-9efb-test").unwrap();
        task.deliverables.delivery_pr_number = Some(42);
        tasks.update(&task).unwrap();
        assert!(!f.app.refresh_prompt_for_delivery(&mut prompt));
        assert!(f.relay().iter().all(|p| !p.is_merge_ready()));
        assert!(
            crate::factory::daemon::runtime::delivery::enqueue_merge_ready_prompt(
                &f.app.cas_dir,
                "sup-3d12-session",
                &prompt,
            )
            .unwrap()
            .is_none()
        );

        // Clearing delivery_pr_number (e.g. request_changes) clears the held state.
        task.deliverables.delivery_pr_number = None;
        tasks.update(&task).unwrap();
        assert!(f.app.refresh_prompt_for_delivery(&mut prompt));
        assert!(!prompt.text.contains("delivery_pr_merge_queued"), "{}", prompt.text);
        assert!(!has_worktree_merge(&prompt.text), "{}", prompt.text);
        assert!(has_gh_pr_op(&prompt.text, "create"), "{}", prompt.text);
        assert!(has_gh_pr_op(&prompt.text, "merge"), "{}", prompt.text);

        // candidate_preparation_pending requires a live process_id.
        std::fs::remove_file(&pr_receipt).unwrap();
        let cand_receipt = receipts.join("53535353-0000-0000-0000-000000000000.json");
        std::fs::write(
            &cand_receipt,
            serde_json::json!({
                "receipt_id": "53535353-0000-0000-0000-000000000000",
                "task_id": "cas-9efb-test",
                "source": "merge-w",
                "process_id": u32::MAX,
                "state": "held",
                "mutation_outcome": "NOT_COMMITTED",
                "result": { "error": { "data": { "reason": "candidate_preparation_pending" } } }
            })
            .to_string(),
        )
        .unwrap();
        assert!(f.app.refresh_prompt_for_delivery(&mut prompt));
        assert!(!prompt.text.contains("candidate_preparation_pending"), "{}", prompt.text);
        assert!(has_gh_pr_op(&prompt.text, "create"), "{}", prompt.text);

        std::fs::write(
            &cand_receipt,
            serde_json::json!({
                "receipt_id": "53535353-0000-0000-0000-000000000000",
                "task_id": "cas-9efb-test",
                "source": "merge-w",
                "process_id": std::process::id(),
                "state": "held",
                "mutation_outcome": "NOT_COMMITTED",
                "result": { "error": { "data": { "reason": "candidate_preparation_pending" } } }
            })
            .to_string(),
        )
        .unwrap();
        assert!(!f.app.refresh_prompt_for_delivery(&mut prompt));
        assert!(f.relay().iter().all(|p| !p.is_merge_ready()));
    }
}

// app-include: cas-cli/tests/factory_app/merge_alert.rs
