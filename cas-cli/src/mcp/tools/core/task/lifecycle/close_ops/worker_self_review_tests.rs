use super::*;
use crate::mcp::tools::core::workflow::premerge_verification::tests::{commit_file, run};
use crate::mcp::tools::core::workflow::premerge_verification::{
    launch_factory_verifier_with, launch_verifier_with, self_review,
};
use cas_types::{AgentRole, Verification, VerificationDispatch};
use std::process::Command;

#[test]
fn worker_self_review_is_advisory_and_never_approves_merge_cas_634f5() {
    for worker_host in [false, true] {
        let mut env = crate::test_support::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run(repo, &["init", "-q", "-b", "main"]);
        run(repo, &["config", "user.name", "Fixture"]);
        run(repo, &["config", "user.email", "fixture@example.invalid"]);
        commit_file(repo, ".gitignore", ".cas/\n", "state");
        let base = commit_file(
            repo,
            "src/lib.rs",
            "pub fn result() -> bool { false }\n",
            "base",
        );
        let remote = tempfile::tempdir().unwrap();
        run(remote.path(), &["init", "-q", "--bare"]);
        run(
            repo,
            &["remote", "add", "origin", remote.path().to_str().unwrap()],
        );
        run(repo, &["push", "-q", "origin", "main"]);
        run(repo, &["checkout", "-q", "-b", "factory/worker"]);
        let first = commit_file(
            repo,
            "src/lib.rs",
            "pub fn result() -> bool { true }\n",
            "delivery",
        );
        let root = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_FACTORY_MODE", "1");
        env.set("CAS_AGENT_ROLE", "worker");
        std::fs::write(
            root.join("config.toml"),
            "[verification]\nenabled=true\n[qa]\nmode='batch'\nevidence_gate=false\n",
        )
        .unwrap();
        let core = CasCore::with_daemon(root.clone(), None, None);
        let mut supervisor = cas_types::Agent::new_with_role(
            "owner".into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        );
        supervisor.factory_session = Some("self-review".into());
        supervisor.pid = Some(std::process::id());
        core.open_agent_store()
            .unwrap()
            .register(&supervisor)
            .unwrap();
        let mut worker =
            cas_types::Agent::new_with_role("worker".into(), "worker".into(), AgentRole::Worker);
        worker.factory_session = Some(
            if worker_host {
                "worker-host"
            } else {
                "self-review"
            }
            .into(),
        );
        if worker_host {
            worker
                .metadata
                .insert("train_owner".into(), "remote-owner".into());
        }
        worker
            .metadata
            .insert("clone_path".into(), repo.display().to_string());
        core.open_agent_store().unwrap().register(&worker).unwrap();
        core.bind_agent_identity(
            worker.id.clone(),
            crate::mcp::AgentIdentitySource::ServerInternal,
        )
        .unwrap();
        let supervisor_core = CasCore::with_daemon(root.clone(), None, None);
        supervisor_core
            .bind_agent_identity(
                supervisor.id.clone(),
                crate::mcp::AgentIdentitySource::ServerInternal,
            )
            .unwrap();
        let mut task = Task::new("cas-634f5-fixture".into(), "A complete delivery".into());
        task.acceptance_criteria = "The delivered result is true".into();
        task.status = TaskStatus::InProgress;
        task.assignee = Some(worker.name.clone());
        task.delivery_mode = cas_types::DeliveryMode::PushBranch;
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: cas_types::WorkTarget {
                repo_selector: "project:fixture".into(),
                target_branch: "main".into(),
            },
            branch: "factory/worker".into(),
            assignee: worker.name.clone(),
            base_sha: base,
        });
        core.open_task_store().unwrap().add(&task).unwrap();
        let reason = "Targeted behaviour verified; full suite deferred to lane CI";
        let since = chrono::Utc::now();
        assert!(self_review::review_receipt(&core, &task, &first, reason).is_err());
        assert!(self_review::park_advisory(&core, &task, &first, reason).is_some());
        let mut no_code = task.clone();
        no_code.execution_note = Some("no-code".into());
        assert!(self_review::park_advisory(&core, &no_code, &first, reason).is_none());
        let mut recovery = task.clone();
        recovery.deliverables.parked_branch = Some("factory/previous-worker".into());
        assert!(self_review::park_advisory(&core, &recovery, &first, reason).is_some());
        assert!(
            core.worker_self_review_with(&task.id, Some(&first), Some(reason), |_, _, _| panic!(
                "unpushed review launched"
            ))
            .is_err()
        );
        run(repo, &["push", "-q", "origin", "factory/worker"]);
        let mut foreign = task.clone();
        foreign.assignee = Some(supervisor.name.clone());
        core.open_task_store().unwrap().update(&foreign).unwrap();
        assert!(
            core.worker_self_review_with(&task.id, Some(&first), Some(reason), |_, _, _| panic!(
                "foreign review launched"
            ))
            .is_err()
        );
        core.open_task_store().unwrap().update(&task).unwrap();
        let launch = |status: &str| {
            let review_root = root.clone();
            let response = root.join("response.json");
            let issues = if status == "rejected" {
                serde_json::json!([{
                    "file":"src/lib.rs", "category":"correctness", "impact":"correctness", "problem":"Missing required behavior", "severity":"blocking",
                    "triage":{"severity":"broken","reach":"secondary","repro":"src/lib.rs lacks required() in the fixture"}
                }])
            } else {
                serde_json::json!([])
            };
            std::fs::write(&response, serde_json::json!({"status":status,"summary":"candidate reviewed","issues":issues.to_string(),"files_reviewed":"src/lib.rs"}).to_string()).unwrap();
            move |_core: &CasCore, _task: &Task, dispatch: &VerificationDispatch| {
                let output = review_root.join(format!("{}.json", dispatch.id));
                launch_factory_verifier_with(
                    &review_root,
                    if worker_host {
                        "worker-host"
                    } else {
                        "self-review"
                    },
                    &dispatch.id,
                    |core, task, dispatch| {
                        launch_verifier_with(core, task, dispatch, output, move |_| {
                            let mut command = Command::new("sh");
                            command
                                .args(["-c", "cat \"$1\"", "self-review"])
                                .arg(response);
                            Ok((command, None))
                        })
                    },
                )
                .unwrap()
                .unwrap()
                .join()
                .unwrap();
                Ok(())
            }
        };
        let review = core.worker_self_review_with(&task.id, Some(&first), Some(reason), |_, _, _| Ok(()))
            .unwrap();
        let review: serde_json::Value =
            serde_json::from_str(&review.content[0].as_text().unwrap().text).unwrap();
        let advisories = review["advisories"].as_array().unwrap();
        assert_eq!(advisories.len(), 1);
        assert_eq!(crate::gates::codes_in(advisories[0].as_str().unwrap()), ["G-166"]);
        let current = core.open_task_store().unwrap().get(&task.id).unwrap();
        let park = |task: &Task, tip: &str| {
            let mut parking = task.clone();
            if let Some(receipt) = self_review::park_advisory(&core, task, tip, reason) {
                parking.notes.push_str(&format!("\n\n{receipt}"));
            }
            core.park_task_awaiting_merge(
                core.open_task_store().unwrap().as_ref(),
                &parking,
                task,
                task,
                "MERGE REQUIRED",
                "delivery",
                Some(tip.into()),
                false,
                Some("factory/worker".into()),
                Some(reason),
                ParkSource::Delivery,
            )
        };
        park(&current, &first).unwrap();
        assert_eq!(
            core.open_task_store()
                .unwrap()
                .get(&task.id)
                .unwrap()
                .status,
            TaskStatus::AwaitingMerge
        );
        let pending = cas_store::get_latest_verification_dispatch_including_self_review(&root, &task.id).unwrap().unwrap();
        let parked_pending = core.open_task_store().unwrap().get(&task.id).unwrap();
        assert!(supervisor_core.prepare_premerge_verification(&parked_pending, repo, "factory/worker", "main").is_err());
        let independent = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
        assert_ne!(independent.id, pending.id);
        assert!(!self_review::is_dispatch(&root, &independent.id).unwrap());
        assert_eq!(cas_store::get_verification_dispatch(&root, &pending.id).unwrap().state,
            cas_types::VerificationDispatchState::Invalidated);
        cas_store::invalidate_verification_dispatch_for_repository_drift(&root, &independent.id).unwrap();
        core.open_task_store().unwrap().update(&current).unwrap();
        core.worker_self_review_with(&task.id, Some(&first), Some(reason), launch("rejected"))
            .unwrap();
        let rejected = cas_store::get_latest_verification_dispatch_including_self_review(&root, &task.id)
            .unwrap()
            .unwrap();
        let response = core.worker_self_review(&task.id, None, None).unwrap();
        let response: serde_json::Value =
            serde_json::from_str(&response.content[0].as_text().unwrap().text).unwrap();
        let verdict: Verification = serde_json::from_value(response["verdict"].clone()).unwrap();
        assert_eq!(verdict.status, VerificationStatus::Rejected);
        assert_eq!(verdict.issues.len(), 1);
        let current = core.open_task_store().unwrap().get(&task.id).unwrap();
        park(&current, &first).unwrap();
        assert_eq!(core.open_task_store().unwrap().get(&task.id).unwrap().status, TaskStatus::AwaitingMerge);
        core.open_task_store().unwrap().update(&current).unwrap();
        assert!(!current.pending_verification);
        assert!(current.deliverables.premerge_approval.is_none());
        assert!(
            cas_store::get_verification_for_dispatch(&root, &rejected.id)
                .unwrap()
                .is_none()
        );
        let second = commit_file(
            repo,
            "src/lib.rs",
            "pub fn result() -> bool { true }\npub fn required() {}\n",
            "complete behavior",
        );
        run(repo, &["push", "-q", "origin", "factory/worker"]);
        core.worker_self_review_with(&task.id, Some(&second), Some(reason), launch("approved"))
            .unwrap();
        let approved = cas_store::get_latest_verification_dispatch_including_self_review(&root, &task.id)
            .unwrap()
            .unwrap();
        assert_ne!(approved.id, rejected.id);
        let current = core.open_task_store().unwrap().get(&task.id).unwrap();
        let receipt = self_review::review_receipt(&core, &current, &second, reason).unwrap();
        assert!(self_review::review_receipt(&core, &current, &first, reason).is_err());
        park(&current, &first).unwrap();
        assert_eq!(core.open_task_store().unwrap().get(&task.id).unwrap().status, TaskStatus::AwaitingMerge);
        core.open_task_store().unwrap().update(&current).unwrap();
        assert!(self_review::review_receipt(&core, &current, &second, "changed proof").is_err());
        let mut changed_plan = current.clone();
        changed_plan.acceptance_criteria = "Another requirement".into();
        assert!(self_review::review_receipt(&core, &changed_plan, &second, reason).is_err());
        let mut changed_cycle = current.clone();
        changed_cycle.deliverables.delivery_cycle += 1;
        assert!(self_review::review_receipt(&core, &changed_cycle, &second, reason).is_err());
        assert!(
            core.worker_self_review(&task.id, None, None)
                .unwrap()
                .is_error
                != Some(true)
        );
        let self_dispatch = cas_store::get_verification_dispatch(&root, &approved.id).unwrap();
        assert_eq!(
            self_dispatch.state,
            cas_types::VerificationDispatchState::Invalidated
        );
        assert!(
            core.open_verification_store()
                .unwrap()
                .get_for_task(&task.id)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            run(repo, &["rev-parse", "main"]),
            run(repo, &["rev-parse", "origin/main"])
        );
        let current = core.open_task_store().unwrap().get(&task.id).unwrap();
        park(&current, &second).unwrap();
        let parked = core.open_task_store().unwrap().get(&task.id).unwrap();
        assert_eq!(parked.status, TaskStatus::AwaitingMerge);
        assert!(parked.notes.lines().any(|line| line == receipt));
        let events = crate::store::open_event_store(&root).unwrap();
        assert_eq!(crate::gates::facts::summarize(events.as_ref(), since).unwrap()["G-170"].refused, 5);
        for event in events.list_by_type(cas_types::EventType::GateRefused, 100).unwrap()
            .into_iter().filter(|event| event.entity_id == "G-170")
        {
            assert_eq!(event.metadata.unwrap()["outcome"], "allowed");
        }
        assert!(
            supervisor_core
                .prepare_premerge_verification(&parked, repo, "factory/worker", "main")
                .is_err()
        );
        let merge_dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id)
            .unwrap()
            .unwrap();
        assert_ne!(merge_dispatch.id, self_dispatch.id);
        assert!(!self_review::is_dispatch(&root, &merge_dispatch.id).unwrap());
        assert!(!receipt.is_empty());
    }
}
