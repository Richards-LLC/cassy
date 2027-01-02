//! From `cas-cli/tests/factory_app/epic_spawn_readiness.rs`; these tests need the installed program.

use crate::ui::factory::app::render_and_ops::epic_workers::spawn_readiness_tests::*;
use crate::store::open_task_store_cached;
use crate::ui::factory::app::render_and_ops::epic_workers::preflight_spawn_base;

fn peer_epic_creator(f: &Fixture) -> impl Fn(&str, Option<&str>) -> cas_types::Task {
    let core = crate::mcp::CasCore::with_daemon(f.root.clone(), None, None);
    crate::store::known_repos::ensure_host_schema().unwrap();
    core.register_agent("peer-lane-creator".into(), "peer-lane-creator".into(), None)
        .unwrap();
    move |title, branch| {
        let request = serde_json::from_value(serde_json::json!({
            "title": title, "task_type": "epic", "risk": "none"
        }))
        .unwrap();
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(core.cas_task_create_with_target(
                request,
                branch.and_then(|_| f.repo.to_str()),
                branch,
                true,
            ))
            .unwrap();
        core.open_task_store()
            .unwrap()
            .list(None)
            .unwrap()
            .into_iter()
            .find(|task| task.title == title)
            .unwrap()
    }
}

#[test]
fn cas_5dc9_unpublished_peer_epic_reports_creator_host_and_publish_remedy() {
    // Two repositories share task JSON and a real bare origin, but not refs.
    // Cover both creation routes; neither may lose the originating host in sync.
    let mut failures = Vec::new();
    for adopted_branch in [
        None,
        Some("epic/$(touch${IFS}SUBSTITUTED)"),
        Some("epic/{a,b}"),
        Some("epic/a!e"),
        Some("epic/a'quote"),
        Some("epic/café"),
        Some("epic/control\u{85}label"),
        Some("epic/invisible\u{202e}label"),
        Some("epic/invisible\u{200b}label"),
    ] {
        let adopted = adopted_branch.is_some();
        with_fixture(|f| {
            crate::cloud::device::DeviceConfig {
                device_id: "source-device".into(), name: None, registered_at: "now".into(),
            }.save().unwrap();
            let create_epic = peer_epic_creator(f);
            let epic = create_epic("Peer-only epic", adopted_branch);
            let branch = epic.branch.as_deref().unwrap();
            let origin_json = serde_json::to_value(&epic).unwrap();
            if origin_json["deliverables"]["epic_branch_origin"]["device_id"] != "source-device" {
                failures.push("creation did not retain device identity".into());
            }
            git(&f.repo, &["checkout", branch]);
            commit(&f.repo, "unpublished-work");
            git(&f.repo, &["checkout", "main"]);
            let tip = git(&f.repo, &["rev-parse", branch]);
            assert!(
                git(
                    &f.origin,
                    &[
                        "for-each-ref",
                        "--format=%(refname)",
                        &format!("refs/heads/{branch}")
                    ]
                )
                .is_empty()
            );
            let peer = f.repo.parent().unwrap().join("peer clone");
            git(
                f.repo.parent().unwrap(),
                &[
                    "clone",
                    "--branch",
                    "main",
                    f.origin.to_str().unwrap(),
                    peer.to_str().unwrap(),
                ],
            );
            let peer_root = crate::store::init_cas_dir(&peer).unwrap();
            std::fs::copy(f.root.join("config.toml"), peer_root.join("config.toml")).unwrap();
            let peer_tasks = open_task_store_cached(&peer_root).unwrap();
            // A different host owns the peer clone in production. Retain the
            // real create assertion, then inject the synced display label.
            let current_host = crate::cloud::device::DeviceConfig::hostname().unwrap();
            assert_eq!(
                epic.deliverables.epic_branch_origin.as_ref().unwrap().host,
                current_host
            );
            let host = format!("source-{current_host}");
            let mut shared_epic = epic.clone();
            shared_epic
                .deliverables
                .epic_branch_origin
                .as_mut()
                .unwrap()
                .host = format!("\u{1b}{host}\r\n\t\u{85}");
            let wire = serde_json::to_vec(&shared_epic).unwrap();
            let shared: cas_types::Task = serde_json::from_slice(&wire).unwrap();
            peer_tasks.add(&shared).unwrap();
            peer_tasks
                .add(&cas_types::Task::new(
                    "cas-peer-child".into(),
                    "Peer child".into(),
                ))
                .unwrap();
            peer_tasks
                .add_dependency(&cas_types::Dependency {
                    from_id: "cas-peer-child".into(),
                    to_id: epic.id.clone(),
                    dep_type: cas_types::DependencyType::ParentChild,
                    created_at: chrono::Utc::now(),
                    created_by: None,
                })
                .unwrap();
            crate::cloud::device::DeviceConfig {
                device_id: "peer-device".into(), name: None, registered_at: "now".into(),
            }.save().unwrap();
            let error = prepare_existing_task(&peer, &peer_root, "cas-peer-child")
                .err()
                .expect("unpublished peer lane must not be recreated")
                .to_string();
            let invisible_label = match branch {
                "epic/invisible\u{202e}label" => Some("epic/invisible\\u{202e}label"),
                "epic/invisible\u{200b}label" => Some("epic/invisible\\u{200b}label"),
                _ => None,
            };
            let control_ref = branch.chars().any(char::is_control) || invisible_label.is_some();
            if let Some(escaped) = invisible_label {
                assert!(error.contains(escaped), "invisible ref must be visible: {error:?}");
                assert!(!error.contains(branch), "invisible ref printed literally: {error:?}");
                if error.lines().any(|line| line.starts_with("git ")) {
                    failures.push(format!("invisible ref produced executable advice: {error:?}"));
                }
                if branch.contains('\u{202e}') {
                    // pin: invisible-ref refusal layout is the terminal-QA fixture.
                    assert_eq!(error, include_str!("../../../docs/design/cli/epic-invisible-ref.capture.txt").trim_end());
                }
            } else if control_ref {
                // pin: control-bearing refs require visible identity and manual action, never a command.
                assert_eq!(error, include_str!("../../../docs/design/cli/epic-control-ref.capture.txt").trim_end());
                if !error.contains("contains control characters") || !error.contains("\\u{85}")
                    || error.lines().any(|line| line.starts_with("git "))
                    || error.chars().any(|c| c.is_control() && c != '\n')
                {
                    failures.push(format!("control-bearing ref lacked safe refusal: {error:?}"));
                }
            } else if !error.contains(&format!("epic branch not published by {host}"))
                || error.lines().count() != 3
                || error.chars().any(|c| c.is_control() && c != '\n')
            {
                failures.push(format!("synced host was not sanitized: {error:?}"));
            }
            if error.contains("spawn refused:") {
                failures.push(format!("shared readiness diagnostic names spawn: {error}"));
            }

            for repo in [&peer, &f.origin] {
                assert!(
                    git(
                        repo,
                        &[
                            "for-each-ref",
                            "--format=%(refname)",
                            &format!("refs/heads/{branch}")
                        ]
                    )
                    .is_empty(),
                    "refusal changed a ref"
                );
            }
            // pin: the terminal fixture is the actual spawn diagnostic after
            // normalizing host/ref identity, not a separately authored renderer.
            let normalized = format!("{}\n", error.lines().map(|line| {
                if line.starts_with("git push ") { "git push origin epic/peer".to_string() }
                else { line.replace(&host, "soundwave").replace(branch, "epic/peer")
                    .replace(&branch.chars().filter(|c| !c.is_control()).collect::<String>(), "epic/peer") }
            }).collect::<Vec<_>>().join("\n"));
            let expected =
                include_str!("../../../docs/design/cli/epic-peer-publication.capture.txt")
                    .to_string();
            if !control_ref && normalized != expected {
                failures.push(format!("diagnostic capture mismatch: {normalized:?}"));
            }
            if branch == "epic/{a,b}" {
                // pin: the displayed quoted command comes from actual peer preparation.
            }
            if control_ref {
                // The source operator may push by hand; the refusal prints no command.
                git(&f.repo, &["push", "origin", branch]);
            } else if let Some(command) = error.lines().find(|line| line.starts_with("git push ")) {
                // Paste the entire displayed line, without stripping any markup.
                let published = run_bash_remedy(&f.repo, command, "");
                if !published.status.success() {
                    failures.push(format!("bash rejected remedy for {branch:?}: {}", String::from_utf8_lossy(&published.stderr)));
                    git(&f.repo, &["push", "origin", branch]);
                }
            } else {
                failures.push(format!("remedy is not a standalone shell line: {error}"));
                // Continue fixture setup so RED also checks published adoption.
                // The aggregated failure below remains authoritative.
                git(&f.repo, &["push", "origin", branch]);
            }
            assert!(
                !f.repo.join("SUBSTITUTED").exists(),
                "paste executed a branch token"
            );
            assert_eq!(git(&f.origin, &["rev-parse", branch]), tip);
            let prep = prepare_existing_task(&peer, &peer_root, "cas-peer-child")
                .expect("published remedy must make peer spawn ready");
            let work = prep.worktree_info.unwrap();
            let checkout = work.base_ref.as_deref().unwrap_or(&work.parent_branch);
            assert_eq!(git(&peer, &["rev-parse", checkout]), tip);
            assert_eq!(git(&f.repo, &["rev-parse", branch]), tip);
            if !adopted {
                git(
                    &f.repo,
                    &["push", "origin", "main:refs/heads/epic/published"],
                );
                let published = create_epic("Adopt existing published lane", Some("epic/published"));
                if published.deliverables.epic_branch_origin.is_some() {
                    failures.push("adopter was stamped as the published lane's origin host".into());
                }
            }
        });
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn dead_epic_target_moves_to_trunk_or_is_listed_apart_cas_3798() {
    with_fixture(|fixture| {
        let tasks = open_task_store_cached(&fixture.root).unwrap();
        let pin = |id: &str| {
            let mut task = cas_types::Task::new(id.into(), "Pinned task".into());
            task.deliverables.work_target = Some(cas_types::WorkTarget {
                repo_selector: "project:bfa1-round2".into(), target_branch: "epic/round2".into(),
            });
            tasks.add(&task).unwrap();
            task.id
        };
        let target = |id: &str| tasks.get(id).unwrap().deliverables.work_target.unwrap().target_branch;
        let preflight = |fixture: &Fixture, id: &str| preflight_spawn_base(&fixture.root, &fixture.repo, Some(id), None, false);

        let behind = pin("cas-behind");
        fixture.advance_parent();
        commit(&fixture.repo, "second-parent-change");
        git(&fixture.repo, &["push", "origin", "main"]);
        for lane_work in [false, true] {
            if lane_work {
                git(&fixture.repo, &["checkout", "-q", "epic/round2"]);
                commit(&fixture.repo, "epic-work");
                git(&fixture.repo, &["checkout", "-q", "main"]);
            }
            let report = preflight(fixture, &behind).unwrap().expect("a lane behind trunk reports the gap");
            assert!(report.contains("2 commit(s) behind main"), "{report}");
            assert_eq!(target(&behind), "epic/round2");
        }
        let (ready, _) = crate::mcp::tools::core::task::list_ready_tasks(&fixture.root, tasks.as_ref()).unwrap();
        assert!(ready.iter().any(|task| task.id == behind));

        git(&fixture.repo, &["branch", "-f", "epic/round2", "main"]);
        let mut epic = tasks.get("cas-round2-epic").unwrap();
        epic.status = cas_types::TaskStatus::Closed;
        tasks.update(&epic).unwrap();
        let absorbed = pin("cas-absorbed");
        let note = preflight(fixture, &absorbed).unwrap().expect("an absorbed lane moves to trunk");
        assert_eq!(target(&absorbed), "main");
        let notes = tasks.get(&absorbed).unwrap().notes;
        assert!(notes.ends_with(&note));
        assert_eq!(preflight(fixture, &absorbed).unwrap(), None);
        assert_eq!(tasks.get(&absorbed).unwrap().notes, notes, "one decision note");
        let prepared = fixture.app.prepare_worker_spawn(Some("round2-worker"), true, Some(&absorbed)).unwrap();
        assert_eq!(prepared.worktree_info.unwrap().parent_branch, "main");

        let epic_target = epic.deliverables.work_target.clone();
        epic.deliverables.work_target.as_mut().unwrap().target_branch = "epic/round2".into();
        tasks.update(&epic).unwrap();
        assert!(preflight(fixture, &epic.id).unwrap_err().starts_with("SPAWN_TARGET_STALE:"));
        assert_eq!(target(&epic.id), "epic/round2");

        let stranded = pin("cas-stranded");
        git(&fixture.repo, &["checkout", "-q", "epic/round2"]);
        commit(&fixture.repo, "unlanded-epic-work");
        git(&fixture.repo, &["checkout", "-q", "main"]);
        epic.deliverables.work_target = epic_target;
        epic.status = cas_types::TaskStatus::Closed;
        tasks.update(&epic).unwrap();
        assert!(preflight(fixture, &stranded).unwrap_err().starts_with("SPAWN_TARGET_STALE:"));
        assert!(fixture.app.prepare_worker_spawn(Some("round2-worker"), true, Some(&stranded))
            .err().unwrap().to_string().starts_with("SPAWN_TARGET_STALE:"));
        assert_eq!(target(&stranded), "epic/round2");
        let (ready, needs_target) =
            crate::mcp::tools::core::task::list_ready_tasks(&fixture.root, tasks.as_ref()).unwrap();
        assert!(ready.iter().any(|task| task.id == absorbed));
        assert!(!ready.iter().any(|task| task.id == stranded));
        assert!(needs_target.iter().any(|(task, _)| task.id == stranded));
        let mut data = crate::ui::factory::director::DirectorData::load_fast(&fixture.root).unwrap();
        crate::pinned_lane::gate_unstaffable(&fixture.root, &mut data);
        assert!(data.start_gated_task_ids.contains(&stranded));
        assert!(!data.start_gated_task_ids.contains(&absorbed));

        git(&fixture.repo, &["branch", "-D", "epic/round2"]);
        assert!(preflight(fixture, &stranded).unwrap().is_some());
        assert_eq!(target(&stranded), "main");
        epic.deliverables.work_target.as_mut().unwrap().target_branch = "epic/round2".into();
        tasks.update(&epic).unwrap();
        assert!(preflight(fixture, &epic.id).unwrap_err().starts_with("SPAWN_TARGET_STALE:"));
    });
}

#[test]
fn worker_starts_on_the_spawn_merge_of_a_diverged_epic_cas_35b30() {
    use crate::ui::factory::app::render_and_ops::epic_workers::assign_task_to_new_worker;
    with_fixture(|f| {
        let tasks = open_task_store_cached(&f.root).unwrap();
        let mut task = tasks.get("cas-round2-child").unwrap();
        let target = cas_types::WorkTarget {
            repo_selector: "project:bfa1-round2".into(),
            target_branch: "epic/round2".into(),
        };
        task.deliverables.work_target = Some(target.clone());
        tasks.update(&task).unwrap();
        git(&f.repo, &["checkout", "-q", "epic/round2"]);
        std::fs::write(f.repo.join("epic-work"), "epic-work").unwrap();
        git(&f.repo, &["add", "epic-work"]);
        git(&f.repo, &["commit", "-q", "-m", &format!("Plan {} on the epic", task.id)]);
        git(&f.repo, &["checkout", "-q", "main"]);
        git(&f.repo, &["push", "origin", "epic/round2"]);
        let epic = git(&f.repo, &["rev-parse", "epic/round2"]);
        f.advance_parent();
        let prep = f.prepare().expect("a clean divergence spawns");
        crate::ui::factory::app::render_and_ops::epic_workers::spawn_base_tests::without_spawn_disk_floor(&f.repo);
        let checkout = prep.run().expect("the worker is cut from the merge").cwd;
        let merge = git(&checkout, &["rev-parse", "HEAD"]);
        assert_eq!(git(&checkout, &["rev-parse", "HEAD^1", "HEAD^2"]), format!("{epic}\n{}", f.base));

        let mut worker = cas_types::Agent::new_with_role(
            "round2-worker-id".into(), "round2-worker".into(), cas_types::AgentRole::Worker,
        );
        worker.metadata.insert("clone_path".into(), checkout.display().to_string());
        crate::store::open_agent_store(&f.root).unwrap().register(&worker).unwrap();
        assert!(assign_task_to_new_worker(&f.root, &task.id, &worker.name));
        let core = crate::mcp::CasCore::with_daemon(f.root.clone(), None, None);
        core.set_agent_id_for_testing(worker.id);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let start = || {
            runtime.block_on(core.cas_task_start(rmcp::handler::server::wrapper::Parameters(
                crate::mcp::tools::IdRequest { id: task.id.clone() },
            )))
        };
        let reopen = || {
            let mut open = tasks.get(&task.id).unwrap();
            open.status = cas_types::TaskStatus::Open;
            tasks.update(&open).unwrap();
        };
        let refused = |tip: &str| {
            let error = start().expect_err("protected work refuses the start");
            assert!(error.message.contains("[G-10]"), "{error}");
            assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), tip);
            assert_eq!(tasks.get(&task.id).unwrap().status, cas_types::TaskStatus::Open);
            error.message
        };

        std::fs::write(checkout.join("initial"), "dirty").unwrap();
        assert!(refused(&merge).contains("uncommitted changes"));
        git(&checkout, &["checkout", "--", "initial"]);
        let earlier_start = |start: Option<cas_types::FactoryBranchStart>| {
            let mut restaffed = tasks.get(&task.id).unwrap();
            restaffed.deliverables.factory_branch_start = start;
            tasks.update(&restaffed).unwrap();
        };
        earlier_start(Some(cas_types::FactoryBranchStart {
            work_target: target.clone(),
            assignee: "earlier-worker".into(),
            branch: "factory/earlier-worker".into(),
            base_sha: epic.clone(),
        }));
        std::fs::write(checkout.join("smuggled"), "smuggled").unwrap();
        git(&checkout, &["add", "smuggled"]);
        git(&checkout, &["commit", "-q", "--amend", "-m", &format!("Merge 'main' into 'epic/round2' ({})", task.id)]);
        let edited = git(&checkout, &["rev-parse", "HEAD"]);
        std::fs::write(checkout.join("initial"), "dirty").unwrap();
        assert!(refused(&edited).contains(&edited));
        git(&checkout, &["reset", "-q", "--hard", &f.base]);
        git(&checkout, &["merge", "-q", "--no-ff", "--no-commit", &epic]);
        std::fs::write(checkout.join("smuggled"), "smuggled").unwrap();
        git(&checkout, &["add", "smuggled"]);
        git(&checkout, &["commit", "-q", "-m", &format!("Merge 'epic/round2' into 'main' ({})", task.id)]);
        let reverse = git(&checkout, &["rev-parse", "HEAD"]);
        assert!(refused(&reverse).contains(&reverse));
        let epic_parent = |branch: &str| {
            let mut lane = tasks.get("cas-round2-epic").unwrap();
            lane.deliverables.work_target.as_mut().unwrap().target_branch = branch.into();
            tasks.update(&lane).unwrap();
        };
        git(&f.repo, &["checkout", "-q", "-b", "staging", &f.base]);
        std::fs::write(f.repo.join("staging"), "staging").unwrap();
        git(&f.repo, &["add", "staging"]);
        git(&f.repo, &["commit", "-q", "-m", &format!("Stage {}", task.id)]);
        git(&f.repo, &["checkout", "-q", "main"]);
        git(&f.repo, &["push", "-q", "origin", "staging"]);
        git(&checkout, &["fetch", "-q", "origin", "staging"]);
        epic_parent("staging");
        git(&checkout, &["reset", "-q", "--hard", &epic]);
        git(&checkout, &["merge", "-q", "--no-ff", "--no-commit", "origin/staging"]);
        std::fs::write(checkout.join("smuggled"), "smuggled").unwrap();
        git(&checkout, &["add", "smuggled"]);
        git(&checkout, &["commit", "-q", "-m", &format!("Merge 'staging' into 'epic/round2' ({})", task.id)]);
        let staged = git(&checkout, &["rev-parse", "HEAD"]);
        let stage = git(&f.repo, &["rev-parse", "staging"]);
        git(&f.repo, &["branch", "unpublished", &f.base]);
        for (parent, tip, named) in [
            ("unpublished", &merge, &merge),
            ("staging", &merge, &merge),
            ("staging", &staged, &stage),
            ("main", &staged, &stage),
        ] {
            epic_parent(parent);
            git(&checkout, &["reset", "-q", "--hard", tip]);
            for tree in ["dirty", "initial"] {
                std::fs::write(checkout.join("initial"), tree).unwrap();
                assert!(refused(tip).contains(named), "{parent} parent, {tip} tip, {tree} tree");
                assert_eq!(std::fs::read_to_string(checkout.join("initial")).unwrap(), tree);
            }
        }
        assert_eq!(git(&f.origin, &["rev-parse", "epic/round2"]), epic);
        git(&checkout, &["reset", "-q", "--hard", &merge]);
        commit(&checkout, "foreign");
        git(&checkout, &["commit", "-q", "--amend", "-m", &format!("fix(cas-abcd): follow up on {}", task.id)]);
        let foreign = git(&checkout, &["rev-parse", "HEAD"]);
        assert!(refused(&foreign).contains(&foreign));
        git(&checkout, &["reset", "-q", "--hard", &merge]);
        std::fs::write(checkout.join("smuggled"), "smuggled").unwrap();
        git(&checkout, &["add", "smuggled"]);
        let tree = git(&checkout, &["write-tree"]);
        let altered = git(&checkout, &["commit-tree", &tree, "-p", &merge, "-p", &epic, "-m", "Sync the epic"]);
        git(&checkout, &["reset", "-q", "--hard", &altered]);
        assert!(refused(&altered).contains(&altered));
        let epic_base = git(&checkout, &["rev-parse", &format!("{epic}^")]);
        git(&checkout, &["reset", "-q", "--hard", &epic_base]);
        std::fs::write(checkout.join("side"), "side").unwrap();
        git(&checkout, &["add", "side"]);
        git(&checkout, &["commit", "-q", "-m", &format!("Side work for {}", task.id)]);
        let side = git(&checkout, &["rev-parse", "HEAD"]);
        git(&checkout, &["reset", "-q", "--hard", &merge]);
        git(&checkout, &["merge", "-q", "--no-ff", "--no-commit", &side]);
        std::fs::write(checkout.join("smuggled"), "smuggled").unwrap();
        git(&checkout, &["add", "smuggled"]);
        git(&checkout, &["commit", "-q", "-m", &format!("Merge side work ({})", task.id)]);
        let carried = git(&checkout, &["rev-parse", "HEAD"]);
        assert!(refused(&carried).contains(&carried));
        git(&checkout, &["reset", "-q", "--hard", &side]);
        git(&checkout, &["merge", "-q", "--no-ff", "-m", "Sync the epic", &epic]);
        let synced = git(&checkout, &["rev-parse", "HEAD"]);
        for (tip, anchor, tree, refusal) in [
            (side.as_str(), Some(epic_base.as_str()), "dirty", "uncommitted changes"),
            (epic.as_str(), Some(epic.as_str()), "dirty", "uncommitted changes"),
            (synced.as_str(), Some(epic.as_str()), "dirty", synced.as_str()),
            (synced.as_str(), None, "initial", synced.as_str()),
        ] {
            git(&checkout, &["reset", "-q", "--hard", tip]);
            let mut inherited = tasks.get(&task.id).unwrap();
            inherited.deliverables.historical_factory_branch_anchors = anchor.into_iter().map(str::to_string).collect();
            tasks.update(&inherited).unwrap();
            std::fs::write(checkout.join("initial"), tree).unwrap();
            assert!(refused(tip).contains(refusal), "{tip} {anchor:?} {tree}");
            assert_eq!(std::fs::read_to_string(checkout.join("initial")).unwrap(), tree);
        }
        earlier_start(None);
        git(&checkout, &["reset", "-q", "--hard", &merge]);

        for (resume, local_only) in [(false, false), (true, false), (true, true)] {
            if resume {
                reopen();
            }
            if resume && !local_only {
                commit(&f.repo, "parent-moved");
                git(&f.repo, &["push", "-q", "origin", "main"]);
            }
            if local_only {
                git(&f.repo, &["remote", "remove", "origin"]);
            }
            start().expect("Cassy's own clean merge starts");
            let started = tasks.get(&task.id).unwrap();
            assert_eq!(started.status, cas_types::TaskStatus::InProgress);
            let boundary = started.deliverables.factory_branch_start.unwrap();
            assert_eq!((boundary.branch.as_str(), boundary.base_sha.as_str()), ("factory/round2-worker", merge.as_str()));
            assert_eq!(started.deliverables.work_target, Some(target.clone()));
            assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), merge);
            assert_eq!(git(&f.repo, &["rev-parse", "epic/round2"]), epic);
            assert_eq!(git(&f.origin, &["rev-parse", "epic/round2"]), epic);
        }
    });
}

/// Fail one launch the way the daemon does: the provisioner resolves the spawn in
/// its own process format, and the launcher's error is what the queue row keeps.
#[cfg(unix)]
fn provision_and_record_refusal(
    f: &Fixture, runtime: &tokio::runtime::Runtime, session: &str, request: i64, task: &str,
) {
    use crate::ui::factory::{launch_provisioner_for_test, run_internal_provisioner};
    use std::os::unix::fs::PermissionsExt;
    let job = tempfile::tempdir().unwrap();
    let (input, output, script) =
        (job.path().join("input.json"), job.path().join("output.json"), job.path().join("provisioner"));
    let context = serde_json::json!({
        "worker_name": "round2-worker", "spawn_type": "named", "isolate": true, "task_id": task,
        "project_path": f.repo, "cas_dir": f.root, "worktree_repo_root": null, "worktree_root": null,
        "epic_branch": null, "current_epic_id": null, "factory_session": session,
    });
    std::fs::write(&input, serde_json::json!({
        "build_hash": cas_sessions::session::build_hash(), "context": context,
    }).to_string()).unwrap();
    run_internal_provisioner(&input, &output).unwrap();
    std::fs::write(&script, format!("#!/bin/sh\ncp '{}' \"$3\"\n", output.display())).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let refusal = runtime.block_on(launch_provisioner_for_test(script, context)).err().unwrap().to_string();
    assert!(refusal.starts_with("resolving spawn context for 'round2-worker'"), "{refusal}");
    crate::ui::factory::daemon::runtime::queue_and_events::report_provision_failure(
        &f.root, session, "supervisor", Some(request), "round2-worker", None, &refusal,
    );
}

#[cfg(unix)]
/// GH #3084: a supervisor kept relaunching against an origin that could not be fetched.
#[test]
fn repeated_origin_refusal_stops_launches_until_fixed_or_cleared_gh3084() {
    use cas_types::{Agent, AgentRole, Task, WorkTarget};
    use rmcp::handler::server::wrapper::Parameters;

    const SESSION: &str = "bfa1-round2";
    with_fixture_env(&[("CAS_AGENT_ROLE", "supervisor"), ("CAS_FACTORY_BUILD_GUARD", "off")], |f| {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let tasks = open_task_store_cached(&f.root).unwrap();
        for id in ["cas-first", "cas-second"] {
            let mut task = Task::new(id.into(), format!("Work on main: {id}"));
            task.deliverables.work_target = Some(WorkTarget {
                repo_selector: "project:bfa1-round2".into(), target_branch: "main".into(),
            });
            tasks.add(&task).unwrap();
        }
        let mut supervisor = Agent::new_with_role("gh3084-supervisor".into(), "supervisor".into(), AgentRole::Supervisor);
        supervisor.factory_session = Some(SESSION.into());
        crate::store::open_agent_store(&f.root).unwrap().register(&supervisor).unwrap();
        let core = crate::mcp::CasCore::with_daemon(f.root.clone(), None, None);
        core.set_agent_id_for_testing(supervisor.id);
        #[cfg(feature = "mcp-proxy")]
        let service = crate::mcp::tools::CasService::new(core, None);
        #[cfg(not(feature = "mcp-proxy"))]
        let service = crate::mcp::tools::CasService::new(core);
        let call = |request: serde_json::Value| {
            runtime.block_on(service.factory(Parameters(serde_json::from_value(request).unwrap())))
                .map(|reply| reply.content[0].as_text().unwrap().text.clone())
                .map_err(|error| error.message.to_string())
        };
        let spawn = |id: &str| call(serde_json::json!({
            "action": "spawn_workers", "task_id": id, "cli": "grok", "isolate": true,
        }));
        let queue = crate::store::open_spawn_queue_store(&f.root).unwrap();
        // Ends each request it returns, so none holds a worker slot.
        let launches = || {
            let requests = queue.poll(SESSION, 10).unwrap();
            for request in &requests {
                queue.record_spawn_state(request.id, cas_store::SpawnLifecycleState::Stopped, None, None).unwrap();
            }
            requests
        };
        let refuse_launch = |f: &Fixture, id: &str| {
            spawn(id).unwrap();
            let request = queue.poll(SESSION, 10).unwrap().pop().unwrap();
            provision_and_record_refusal(f, &runtime, SESSION, request.id, id);
        };

        f.offline();
        refuse_launch(f, "cas-first");
        refuse_launch(f, "cas-second");
        let stopped = spawn("cas-first").unwrap_err();
        assert!(stopped.contains("fetch from origin for 'main' failed") && stopped.contains("STOP: refused 3 times"), "{stopped}");
        let staffed = call(serde_json::json!({"action": "staff_ready", "task_ids": ["cas-second"]})).unwrap();
        assert!(staffed.contains("cas-second refused") && staffed.contains("STOP: refused 4 times"), "{staffed}");
        assert!(launches().is_empty());

        // Work on another lane does not meet the cause.
        spawn("cas-round2-child").unwrap();
        assert_eq!(launches().len(), 1);

        git(&f.repo, &["remote", "set-url", "origin", f.origin.to_str().unwrap()]);
        spawn("cas-first").unwrap();
        assert_eq!(launches().len(), 1, "a repaired origin starts work again");

        f.offline();
        assert!(spawn("cas-first").unwrap_err().contains("STOP"));
        // The fixture has no provider login, so only the clearance is under test.
        let _ = runtime.block_on(crate::ops::fleet::run_worker_operation(
            &f.root, SESSION,
            crate::ops::fleet::WorkerOperation::Spawn { count: 1, task_id: Some("cas-second".into()) },
        ));
        launches();
        spawn("cas-first").unwrap();
        assert_eq!(launches().len(), 1, "the operator cleared the stop");

        // A lane that must move to contain its parent, checked out with an edit.
        git(&f.repo, &["remote", "set-url", "origin", f.origin.to_str().unwrap()]);
        let checkout = f.repo.parent().unwrap().join("lane");
        git(&f.repo, &["worktree", "add", "-q", checkout.to_str().unwrap(), "epic/round2"]);
        f.advance_parent();
        let tracked = git(&checkout, &["ls-files"]).lines().next().unwrap().to_owned();
        std::fs::write(checkout.join(&tracked), "unsaved edit").unwrap();
        let state = || (git(&checkout, &["rev-parse", "HEAD"]), git(&checkout, &["status", "--porcelain"]),
            std::fs::read_to_string(checkout.join(&tracked)).unwrap());
        let before = state();
        refuse_launch(f, "cas-round2-child");
        refuse_launch(f, "cas-round2-child");
        let stopped = spawn("cas-round2-child").unwrap_err();
        assert!(stopped.contains("checked out with tracked changes") && stopped.contains("STOP: refused 3 times"), "{stopped}");
        assert!(launches().is_empty());
        assert_eq!(state(), before, "the edited checkout is untouched");

        git(&checkout, &["checkout", "-q", "--", &tracked]);
        spawn("cas-round2-child").unwrap();
        assert_eq!(launches().len(), 1, "a clean lane starts work again");
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), before.0, "checking moves no branch");
    });
}
