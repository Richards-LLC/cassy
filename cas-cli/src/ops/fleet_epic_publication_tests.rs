use super::{FocusEpic, focus_epic};
use std::path::Path;

fn git(repo: &Path, args: &[&str]) -> String {
    let result = crate::bounded_process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap().trim().to_string()
}

fn with_fixture(check: impl FnOnce(&Path, &Path, &Path, &str)) {
    with_fixture_as("supervisor", check);
}

fn with_fixture_as(role: &str, check: impl FnOnce(&Path, &Path, &Path, &str)) {
    let temp = tempfile::TempDir::new().unwrap();
    let home = tempfile::TempDir::new().unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::with_vars(&[
        ("HOME", home.path().to_str().unwrap()),
        (
            "XDG_CONFIG_HOME",
            home.path().join(".config").to_str().unwrap(),
        ),
        ("CAS_PUSH_EPIC_BRANCH", "0"),
        ("CAS_AGENT_ROLE", role),
    ]);
    let origin = temp.path().join("origin.git");
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(temp.path(), &["init", "--bare", origin.to_str().unwrap()]);
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@cas.test"]);
    git(&repo, &["config", "user.name", "Cassy Test"]);
    std::fs::write(repo.join("base"), "old").unwrap();
    git(&repo, &["add", "base"]);
    git(&repo, &["commit", "-m", "base"]);
    git(&repo, &["branch", "epic/unpublished"]);
    std::fs::write(repo.join("base"), "current").unwrap();
    git(&repo, &["commit", "-am", "advance parent"]);
    let base = git(&repo, &["rev-parse", "main"]);
    git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&repo, &["push", "origin", "main"]);
    let root = crate::store::init_cas_dir(&repo).unwrap();
    env.set("CAS_ROOT", &root);
    std::fs::write(
        root.join("config.toml"),
        "[project]\ncanonical_id = \"publication-test\"\n",
    )
    .unwrap();
    let mut epic = cas_types::Task::new("cas-unpublished".into(), "Unpublished epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/unpublished".into());
    epic.deliverables.epic_branch_origin =
        crate::mcp::tools::core::task::lifecycle::epic_lane::branch_origin("epic/unpublished");
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:publication-test".into(),
        target_branch: "main".into(),
    });
    crate::store::open_task_store(&root)
        .unwrap()
        .add(&epic)
        .unwrap();
    let metadata = crate::ui::factory::metadata_path("publication-test");
    std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    let session = crate::ui::factory::create_metadata(
        "publication-test",
        12345,
        "supervisor",
        &[],
        None,
        repo.to_str(),
        None,
    );
    std::fs::write(metadata, serde_json::to_string(&session).unwrap()).unwrap();
    check(&repo, &origin, &root, &base);
}

fn focus(root: &Path) -> String {
    focus_epic(
        root,
        "publication-test",
        FocusEpic::Pin {
            epic_id: "cas-unpublished",
            delivery_mode: None,
        },
    )
    .unwrap()
}

#[test]
fn cas_bfa1_focus_publishes_missing_epic_and_advances_stale_local() {
    for provenance in ["matching", "missing", "renamed"] {
        with_fixture(|repo, origin, root, base| {
            let tasks = crate::store::open_task_store(root).unwrap();
            let mut epic = tasks.get("cas-unpublished").unwrap();
            match provenance {
                "missing" => epic.deliverables.epic_branch_origin = None,
                "renamed" => {
                    epic.deliverables
                        .epic_branch_origin
                        .as_mut()
                        .unwrap()
                        .branch = "epic/previous".into()
                }
                _ => {}
            }
            tasks.update(&epic).unwrap();
            let previous = git(repo, &["rev-parse", "epic/unpublished"]);
            let receipt = focus(root);
            if provenance != "matching" {
                assert!(
                    git(
                        origin,
                        &[
                            "for-each-ref",
                            "--format=%(refname)",
                            "refs/heads/epic/unpublished"
                        ]
                    )
                    .is_empty(),
                    "{receipt}"
                );
                assert_eq!(
                    git(repo, &["rev-parse", "epic/unpublished"]),
                    previous,
                    "unowned or renamed refs must not be advanced before publication is refused: {receipt}"
                );
                return;
            }
            assert_eq!(
                git(&origin, &["rev-parse", "refs/heads/epic/unpublished"]),
                base,
                "focus must publish the missing remote epic at its recorded base"
            );
            assert_eq!(git(&repo, &["rev-parse", "epic/unpublished"]), base);
            focus(root);
            assert_eq!(git(repo, &["rev-parse", "epic/unpublished"]), base);
            assert_eq!(git(origin, &["rev-parse", "refs/heads/epic/unpublished"]), base);
        });
    }
}


#[test]
fn cas_bfa1_self_target_preserves_tip_and_recorded_parent_preserves_unique_work() {
    with_fixture(|repo, origin, root, _| {
        let store = crate::store::open_task_store(root).unwrap();
        let mut epic = store.get("cas-unpublished").unwrap();
        epic.deliverables
            .work_target
            .as_mut()
            .unwrap()
            .target_branch = "epic/unpublished".into();
        store.update(&epic).unwrap();
        let old = git(repo, &["rev-parse", "epic/unpublished"]);
        let receipt = focus(root);
        assert_eq!(git(repo, &["rev-parse", "epic/unpublished"]), old);
        assert_eq!(git(origin, &["rev-parse", "epic/unpublished"]), old);
        assert!(
            receipt.contains("unchanged") && !receipt.contains("FAST-FORWARDED"),
            "{receipt}"
        );
    });
    with_fixture(|repo, origin, root, _| {
        git(repo, &["checkout", "epic/unpublished"]);
        std::fs::write(repo.join("unique"), "operator work").unwrap();
        git(repo, &["add", "unique"]);
        git(repo, &["commit", "-m", "unique work"]);
        let tip = git(repo, &["rev-parse", "HEAD"]);
        let receipt = focus(root);
        assert_eq!(git(repo, &["rev-parse", "epic/unpublished"]), tip);
        assert_eq!(git(origin, &["rev-parse", "epic/unpublished"]), tip);
        assert!(
            receipt.contains("unique local commit") && receipt.contains("unchanged"),
            "{receipt}"
        );
    });
}

#[test]
fn cas_bfa1_existing_remote_divergence_is_preserved() {
    with_fixture(|repo, origin, root, base| {
        git(origin, &["update-ref", "refs/heads/epic/unpublished", base]);
        git(repo, &["checkout", "epic/unpublished"]);
        std::fs::write(repo.join("unique"), "local work").unwrap();
        git(repo, &["add", "unique"]);
        git(repo, &["commit", "-m", "local work"]);
        let local = git(repo, &["rev-parse", "HEAD"]);
        let receipt = focus(root);
        assert_eq!(git(repo, &["rev-parse", "epic/unpublished"]), local);
        assert_eq!(git(origin, &["rev-parse", "epic/unpublished"]), base);
        assert!(receipt.contains("DIVERGED"), "{receipt}");
        assert_eq!(
            std::fs::read_to_string(repo.join("unique")).unwrap(),
            "local work"
        );
    });
}

#[cfg(unix)]
#[test]
fn cas_bfa1_expected_absent_publication_does_not_replace_racing_remote() {
    use std::os::unix::fs::PermissionsExt;
    with_fixture(|repo, origin, root, _| {
        let old = git(repo, &["rev-parse", "main~1"]);
        let hook = repo.join(".git/hooks/pre-push");
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\ngit --git-dir='{}' update-ref refs/heads/epic/unpublished '{}'\n",
                origin.display(),
                old
            ),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let receipt = focus(root);
        assert_eq!(
            git(origin, &["rev-parse", "epic/unpublished"]),
            old,
            "a concurrent creator must not be overwritten"
        );
        assert!(
            receipt.contains("UNPUBLISHED") && receipt.contains("expected-absent"),
            "{receipt}"
        );
    });
}

#[test]
fn cas_bfa1_round3_focus_refuses_deleted_local_and_remote_lane() {
    with_fixture(|repo, origin, root, _| {
        let tasks = crate::store::open_task_store(root).unwrap();
        let mut epic = tasks.get("cas-unpublished").unwrap();
        let host = crate::cloud::device::DeviceConfig::hostname().unwrap();
        epic.deliverables.epic_branch_origin = Some(cas_types::EpicBranchOrigin {
            branch: "epic/unpublished".into(),
            host: format!("\n{host}\r\u{7}"),
            device_id: None,
        });
        tasks.update(&epic).unwrap();
        git(repo, &["branch", "-D", "epic/unpublished"]);
        let receipt = focus(root);
        assert!(
            receipt.contains(&format!("epic branch missing on originating host {host}"))
                && receipt.contains("Restore epic/unpublished from a known commit or backup")
                && !receipt.contains("not published by")
                && !receipt.contains("git push")
                && !receipt.contains("spawn refused:")
                && receipt.lines().any(|line| line == "git reflog --all"),
            "source host needs recovery advice and a clean command line: {receipt}"
        );
        // pin: actual focus advice keeps the recovery command free of receipt prose.
        let diagnostic = receipt
            .split("EPIC BRANCH UNVERIFIED: ")
            .nth(1)
            .unwrap()
            .split("\nBranch readiness requires attention.")
            .next()
            .unwrap();
        assert_eq!(
            format!("{}\n", diagnostic.replace(&host, "soundwave")),
            include_str!("../../../docs/design/cli/epic-source-recovery.capture.txt")
        );
        for path in [repo, origin] {
            assert!(
                git(
                    path,
                    &[
                        "for-each-ref",
                        "--format=%(refname)",
                        "refs/heads/epic/unpublished"
                    ]
                )
                .is_empty()
            );
        }
        let mut failures = Vec::new();
        for (source_id, local_id, same_host, source_here) in [
            (None, None, true, true),
            (None, None, false, false),
            (None, Some("local"), true, true),
            (None, Some("local"), false, false),
            (Some("local"), Some("local"), true, true),
            (Some("local"), Some("local"), false, true),
            (Some("source"), Some("local"), true, false),
            (Some("source"), Some("local"), false, false),
            (Some("source"), None, true, false),
        ] {
            match local_id {
                Some(id) => crate::cloud::device::DeviceConfig {
                    device_id: id.into(),
                    name: None,
                    registered_at: "now".into(),
                }
                .save()
                .unwrap(),
                None => crate::cloud::device::DeviceConfig::delete().unwrap(),
            }
            let mut wire = serde_json::to_value(&epic).unwrap();
            wire["deliverables"]["epic_branch_origin"]["device_id"] = serde_json::json!(source_id);
            wire["deliverables"]["epic_branch_origin"]["host"] = serde_json::json!(if same_host {
                host.clone()
            } else {
                format!("peer-{host}")
            });
            tasks
                .update_if_current(
                    &serde_json::from_value(wire).unwrap(),
                    &tasks.get(&epic.id).unwrap(),
                )
                .unwrap();
            let receipt = focus(root);
            // pin: source identity chooses restore advice, while peers must publish.
            if receipt.contains("missing on originating host") != source_here {
                failures.push(format!(
                    "source={source_id:?} local={local_id:?} same_host={same_host}: {receipt}"
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    });
}

#[test]
fn cas_bfa1_dirty_checkout_and_unreachable_origin_are_preserved() {
    with_fixture(|repo, origin, root, _| {
        git(repo, &["checkout", "epic/unpublished"]);
        let old = git(repo, &["rev-parse", "HEAD"]);
        std::fs::write(repo.join("base"), "uncommitted work").unwrap();
        let receipt = focus(root);
        assert_eq!(git(repo, &["rev-parse", "HEAD"]), old);
        assert_eq!(
            std::fs::read_to_string(repo.join("base")).unwrap(),
            "uncommitted work"
        );
        assert!(
            git(
                origin,
                &[
                    "ls-remote",
                    "--heads",
                    origin.to_str().unwrap(),
                    "refs/heads/epic/unpublished"
                ]
            )
            .is_empty()
        );
        assert!(
            receipt.contains("UNVERIFIED") && receipt.contains("tracked changes"),
            "{receipt}"
        );
    });
    with_fixture(|repo, _, root, _| {
        let old = git(repo, &["rev-parse", "epic/unpublished"]);
        git(
            repo,
            &[
                "remote",
                "set-url",
                "origin",
                "/nonexistent/cas-bfa1-origin.git",
            ],
        );
        let receipt = focus(root);
        assert_eq!(git(repo, &["rev-parse", "epic/unpublished"]), old);
        assert!(
            receipt.contains("UNVERIFIED") && receipt.contains("origin presence"),
            "{receipt}"
        );
    });
}

#[test]
fn cas_bfa1_failed_base_fetch_does_not_publish_local_fallback() {
    with_fixture(|repo, origin, root, _| {
        git(origin, &["update-ref", "-d", "refs/heads/main"]);
        let old = git(repo, &["rev-parse", "epic/unpublished"]);
        let receipt = focus(root);
        assert!(
            receipt.contains("UNVERIFIED")
                && receipt.contains("base")
                && receipt.contains("fetch failed"),
            "{receipt}"
        );
        assert_eq!(git(repo, &["rev-parse", "epic/unpublished"]), old);
        assert!(
            git(
                origin,
                &[
                    "for-each-ref",
                    "--format=%(refname)",
                    "refs/heads/epic/unpublished"
                ]
            )
            .is_empty()
        );
    });
}

#[test]
fn cas_bfa1_round3_focus_refuses_cancelled_epic() {
    with_fixture(|repo, origin, root, _| {
        let tasks = crate::store::open_task_store(root).unwrap();
        let mut epic = tasks.get("cas-unpublished").unwrap();
        epic.status = cas_types::TaskStatus::Cancelled;
        tasks.update(&epic).unwrap();
        let error = focus_epic(
            root,
            "publication-test",
            FocusEpic::Pin {
                epic_id: "cas-unpublished",
                delivery_mode: None,
            },
        )
        .unwrap_err()
        .to_string();

        assert!(
            git(
                origin,
                &[
                    "for-each-ref",
                    "--format=%(refname)",
                    "refs/heads/epic/unpublished"
                ]
            )
            .is_empty()
        );
        assert_eq!(
            git(repo, &["rev-parse", "epic/unpublished"]),
            git(repo, &["rev-parse", "main~1"])
        );
    });
}

#[test]
fn cas_bfa1_round4_focus_no_parent_preserves_old_tag_tip() {
    for self_target in [true, false] {
        with_fixture(|repo, origin, root, _| {
            let tasks = crate::store::open_task_store(root).unwrap();
            let mut epic = tasks.get("cas-unpublished").unwrap();
            epic.deliverables.work_target = self_target.then(|| cas_types::WorkTarget {
                repo_selector: "project:publication-test".into(),
                target_branch: "epic/unpublished".into(),
            });
            tasks.update(&epic).unwrap();
            let old = git(repo, &["rev-parse", "epic/unpublished"]);
            git(repo, &["tag", "hotfix-base", &old]);
            let receipt = focus(root);
            assert_eq!(git(repo, &["rev-parse", "epic/unpublished"]), old);
            assert_eq!(git(origin, &["rev-parse", "epic/unpublished"]), old);
            assert!(
                receipt.contains("published") && !receipt.contains("FAST-FORWARDED"),
                "{receipt}"
            );
        });
    }
}

/// GH #1871: spawn_workers without task_id, then the first child assignment
/// (update assignee, or create with an assignee), is the first time the epic
/// reaches a worker; origin must have the lane afterwards.
#[test]
fn cas_2c0b_assigning_first_child_publishes_unpublished_epic() {
    let mut unpublished = Vec::new();
    for entry in ["update", "create", "start", "unowned", "pinned"] {
        let role = if entry == "start" { "worker" } else { "supervisor" };
        with_fixture_as(role, |_repo, origin, root, base| {
            let core = crate::mcp::CasCore::with_daemon(root.to_path_buf(), None, None);
            let agents = core.open_agent_store().unwrap();
            agents.init().unwrap();
            let supervisor = cas_types::Agent::new_with_role(
                "sup".into(), "sup".into(), cas_types::AgentRole::Supervisor,
            );
            agents.register(&supervisor).unwrap();
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let worker = cas_types::Agent::new_with_role(
                "spawned-worker-id".into(), "spawned-worker".into(), cas_types::AgentRole::Worker,
            );
            agents.register(&worker).unwrap();
            core.set_agent_id_for_testing(if entry == "start" { worker.id } else { supervisor.id });
            if entry != "create" {
                let tasks = crate::store::open_task_store(root).unwrap();
                if entry == "unowned" {
                    let mut epic = tasks.get("cas-unpublished").unwrap();
                    epic.deliverables.epic_branch_origin = None;
                    tasks.update(&epic).unwrap();
                }
                let mut child = cas_types::Task::new("cas-child".into(), "Child".into());
                if entry == "pinned" {
                    child.deliverables.work_target_pinned = true;
                    child.deliverables.work_target = Some(cas_types::WorkTarget {
                        repo_selector: "project:publication-test".into(),
                        target_branch: "main".into(),
                    });
                }
                tasks.add(&child).unwrap();
                tasks
                    .add_dependency(&cas_types::Dependency::new(
                        "cas-child".into(),
                        "cas-unpublished".into(),
                        cas_types::DependencyType::ParentChild,
                    ))
                    .unwrap();
                if entry != "start" {
                    let request: crate::mcp::tools::TaskUpdateRequest = serde_json::from_value(
                        serde_json::json!({"id": "cas-child", "assignee": "spawned-worker"}),
                    )
                    .unwrap();
                    runtime
                        .block_on(core.cas_task_update(rmcp::handler::server::wrapper::Parameters(request)))
                        .unwrap();
                } else {
                    runtime
                        .block_on(core.cas_task_start(rmcp::handler::server::wrapper::Parameters(
                            crate::mcp::tools::IdRequest { id: "cas-child".into() },
                        )))
                        .unwrap();
                }
            } else {
                let request: crate::mcp::tools::TaskCreateRequest = serde_json::from_value(
                    serde_json::json!({
                        "title": "Child created for a spawned worker",
                        "epic": "cas-unpublished",
                        "assignee": "spawned-worker",
                        "risk": "none",
                    }),
                )
                .unwrap();
                runtime
                    .block_on(core.cas_task_create(rmcp::handler::server::wrapper::Parameters(request)))
                    .unwrap();
            }
            let remote = git(origin, &["for-each-ref", "--format=%(objectname)", "refs/heads/epic/unpublished"]);
            if entry == "unowned" || entry == "pinned" {
                assert!(remote.is_empty(), "assignment must preserve unowned or unrelated lanes");
            } else if remote != base {
                unpublished.push(entry);
            }
        });
    }
    assert!(unpublished.is_empty(), "first assignment left the epic lane off origin via: {unpublished:?}");
}

/// cas-0d51: publishing a freshly created epic branch at verified origin/main
/// succeeds through the real fast-rows pre-push hook even when the supervisor
/// checkout is dirty on an unrelated branch (leaving dirty files intact),
/// while a new epic branch carrying unproven commits is still refused [H-38].
#[cfg(unix)]
#[test]
fn cas_0d51_publishes_new_epic_at_origin_main_from_dirty_unrelated_checkout_and_refuses_unproven() {
    use std::os::unix::fs::PermissionsExt;

    with_fixture(|repo, origin, root, base| {
        let scripts_dst = repo.join("scripts");
        std::fs::create_dir_all(&scripts_dst).unwrap();
        for (name, body) in [
            (
                "fast-rows-pre-push.sh",
                include_str!("../../../scripts/fast-rows-pre-push.sh"),
            ),
            (
                "worker-run.sh",
                include_str!("../../../scripts/worker-run.sh"),
            ),
            (
                "classify-web-inputs.py",
                include_str!("../../../scripts/classify-web-inputs.py"),
            ),
        ] {
            std::fs::write(scripts_dst.join(name), body).unwrap();
        }
        let hook = repo.join(".git/hooks/pre-push");
        std::fs::write(
            &hook,
            "#!/bin/sh\nexec bash scripts/fast-rows-pre-push.sh \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Prepare a second unpublished epic carrying an unproven commit ahead of origin/main.
        git(repo, &["checkout", "-q", "-b", "epic/unproven", base]);
        std::fs::write(repo.join("unproven.txt"), "unproven commit\n").unwrap();
        git(repo, &["add", "unproven.txt"]);
        git(repo, &["commit", "-q", "-m", "unproven epic change"]);
        let mut unproven = cas_types::Task::new("cas-unproven".into(), "Unproven epic".into());
        unproven.task_type = cas_types::TaskType::Epic;
        unproven.branch = Some("epic/unproven".into());
        unproven.deliverables.epic_branch_origin =
            crate::mcp::tools::core::task::lifecycle::epic_lane::branch_origin("epic/unproven");
        unproven.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:publication-test".into(),
            target_branch: "main".into(),
        });
        crate::store::open_task_store(root)
            .unwrap()
            .add(&unproven)
            .unwrap();

        // Move the supervisor checkout to an unrelated branch with both tracked
        // modifications and an untracked file.
        git(repo, &["checkout", "-q", "-b", "feature/unrelated", base]);
        std::fs::write(repo.join("base"), "dirty tracked edit\n").unwrap();
        std::fs::write(repo.join("scratch.txt"), "untracked operator notes\n").unwrap();
        let base_before = std::fs::read(repo.join("base")).unwrap();
        let scratch_before = std::fs::read(repo.join("scratch.txt")).unwrap();
        git(repo, &["update-ref", "refs/remotes/origin/main", base]);

        // Positive case: fresh epic at verified origin/main publishes cleanly.
        let receipt = focus(root);
        assert_eq!(
            git(origin, &["rev-parse", "refs/heads/epic/unpublished"]),
            base,
            "origin must receive epic/unpublished at exact origin/main: {receipt}"
        );
        assert_eq!(git(repo, &["symbolic-ref", "--short", "HEAD"]), "feature/unrelated");
        assert_eq!(std::fs::read(repo.join("base")).unwrap(), base_before);
        assert_eq!(std::fs::read(repo.join("scratch.txt")).unwrap(), scratch_before);

        // Negative control: unproven commit ahead of origin/main is refused [H-38].
        let refused = focus_epic(
            root,
            "publication-test",
            FocusEpic::Pin {
                epic_id: "cas-unproven",
                delivery_mode: None,
            },
        )
        .unwrap();
        assert!(
            refused.contains("[H-38]"),
            "unproven epic commits must still be refused by pre-push: {refused}"
        );
        assert!(
            git(
                origin,
                &["for-each-ref", "--format=%(refname)", "refs/heads/epic/unproven"]
            )
            .is_empty(),
            "origin must remain untouched after pre-push refusal"
        );
        assert_eq!(std::fs::read(repo.join("base")).unwrap(), base_before);
        assert_eq!(std::fs::read(repo.join("scratch.txt")).unwrap(), scratch_before);
    });
}
