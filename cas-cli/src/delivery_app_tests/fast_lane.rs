//! `fast_lane` eligibility through the `cas` application: the review-finding
//! label and the adversarial review tier come from the application.

use std::path::Path;

use cas_types::{Task, TaskType};

use crate::bounded_process::Command;
use crate::fast_lane::*;

fn pulse_card() -> FastLaneConfig {
    FastLaneConfig {
        enabled: true,
        paths: vec!["apps/frontend/app/src/**".into(), "apps/frontend/locales/**".into()],
        deny: vec!["apps/frontend/app/src/middleware/**".into(), "**/*auth*".into()],
        max_files: 3,
        max_lines: 300,
        merge_checks: vec!["PR gate".into()],
        receipt_checks: vec!["Hermetic e2e".into()],
        receipt_statuses: vec!["Vercel".into()],
        receipt_window_mins: 30,
    }
}

fn task(kind: TaskType, labels: &[&str]) -> Task {
    let mut task = Task::new("cas-f1x0".into(), "Fix the grid".into());
    task.task_type = kind;
    task.labels = labels.iter().map(|label| label.to_string()).collect();
    task
}

fn changes(paths: &[&str]) -> Vec<Change> {
    paths.iter().map(|path| Change { path: path.to_string(), lines: 40 }).collect()
}

#[test]
fn eligibility_admits_a_small_frontend_hotfix_and_names_each_refusal() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let lane = pulse_card();
    let page = "apps/frontend/app/src/pages/admin/creator.vue";
    let bug = task(TaskType::Bug, &[]);
    assert_eq!(
        evaluate(&lane, &bug, &changes(&[page, "apps/frontend/locales/en.json"])),
        Eligibility::Eligible { files: 2, lines: 80 }
    );
    assert_eq!(
        evaluate(&lane, &task(TaskType::Feature, &[HOTFIX_LABEL]), &changes(&[page])),
        Eligibility::Eligible { files: 1, lines: 40 }
    );
    for (kind, labels, paths) in [
        (TaskType::Bug, vec![], vec![page, "apps/frontend/server/api/creators.ts"]),
        (TaskType::Bug, vec![], vec!["apps/frontend/app/src/composables/oauth.ts"]),
        (TaskType::Bug, vec![], vec![page, page, page, page]),
        (TaskType::Feature, vec![], vec![page]),
        (TaskType::Epic, vec![HOTFIX_LABEL], vec![page]),
    ] {
        assert!(matches!(evaluate(&lane, &task(kind, &labels), &changes(&paths)), Eligibility::Refused(_)));
    }
}

fn check(name: &str, state: State) -> Check {
    Check { name: name.into(), state, url: Some(format!("https://ci/{name}")), run_id: Some("41".into()) }
}

#[test]
fn an_attributable_failure_opens_a_revert_pr_for_the_merge() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin.git");
    let repo = dir.path().join("work");
    let run = |cwd: &Path, args: &[&str]| {
        let out = Command::new("git")
            .current_dir(cwd)
            .args(["-c", "user.name=QA", "-c", "user.email=qa@example.test"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run(dir.path(), &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    run(dir.path(), &["clone", "-q", origin.to_str().unwrap(), "work"]);
    run(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    run(&repo, &["config", "user.name", "QA"]);
    run(&repo, &["config", "user.email", "qa@example.test"]);
    let page = repo.join("apps/frontend/app/src/pages/creator.vue");
    std::fs::create_dir_all(page.parent().unwrap()).unwrap();
    std::fs::write(&page, "<div class=\"grid\"/>\n").unwrap();
    run(&repo, &["add", "."]);
    run(&repo, &["commit", "-qm", "base"]);
    run(&repo, &["push", "-q", "origin", "HEAD:main"]);
    run(&repo, &["checkout", "-qb", "factory/fix"]);
    std::fs::write(&page, "<div class=\"grid grid-cols-2\"/>\n").unwrap();
    run(&repo, &["commit", "-qam", "fix grid"]);
    let head = run(&repo, &["rev-parse", "HEAD"]);
    assert_eq!(
        evaluate_delivery(&pulse_card(), &task(TaskType::Bug, &[]), &repo, "main", &head),
        Eligibility::Eligible { files: 1, lines: 2 }
    );
    run(&repo, &["checkout", "-q", "main"]);
    run(&repo, &["merge", "-q", "--no-ff", "-m", "merge fix", "factory/fix"]);
    run(&repo, &["push", "-q", "origin", "main"]);
    let merge = run(&repo, &["rev-parse", "HEAD"]);

    let args = dir.path().join("gh-args");
    let gh = dir.path().join("gh");
    std::fs::write(
        &gh,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho https://github.com/o/r/pull/614\n", args.display()),
    )
    .unwrap();
    std::os::unix::fs::PermissionsExt::set_mode(&mut std::fs::metadata(&gh).unwrap().permissions(), 0o755);
    std::fs::set_permissions(&gh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let url = open_revert_pr(&repo, "main", &merge, "cas-f1x0", &check("Hermetic e2e", State::Failure), "it passed on the first parent", &gh)
        .unwrap();
    assert_eq!(url, "https://github.com/o/r/pull/614");
    let reverted = run(&origin, &["rev-parse", "refs/heads/fast-lane-revert/cas-f1x0^{tree}"]);
    assert_eq!(reverted, run(&origin, &[ "rev-parse", &format!("{merge}^1^{{tree}}")]));
    let sent = std::fs::read_to_string(&args).unwrap();
    assert!(
        sent.starts_with("pr\ncreate\n--base\nmain\n--head\nfast-lane-revert/cas-f1x0\n"),
        "{sent}"
    );
    assert!(sent.contains("https://ci/Hermetic e2e"), "{sent}");
    assert!(run(&repo, &["worktree", "list"]).lines().count() == 1, "scratch worktree removed");
}
