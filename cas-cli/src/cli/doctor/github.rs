//! GitHub origin, issue repository, and release diagnostics.

use std::path::Path;
use std::time::Duration;

use crate::config::Config;

use super::{Check, CheckStatus};

/// cas-9734: lesson recurrence for the newest release runs, from the
/// lesson-recurrence.json release-learning.py writes; absent where none ran.
pub(super) fn lesson_recurrence_check(runs: &[crate::cli::release_report::LessonRecurrence]) -> Option<Check> {
    let latest = runs.first()?;
    let mut message = format!("Lesson recurrence: v{} {}", latest.version, latest.summary());
    if runs.len() > 1 {
        let trend: Vec<String> = runs
            .iter()
            .take(5)
            .map(|run| format!("v{} {:.0}%", run.version, run.rate * 100.0))
            .collect();
        message.push_str(&format!("; trend: {}", trend.join(", ")));
    }
    if latest.recurrences == 0 {
        return Some(Check::new("lesson recurrence", CheckStatus::Ok, message));
    }
    message.push_str(" — a repeated lesson needs a P0/P1 task that removes the cause (--learn … --task <id>)");
    Some(Check::new("lesson recurrence", CheckStatus::Warning, message))
}

/// cas-dd56: open GitHub issues whose every referencing task is closed with
/// its delivery in a release tag. Partial lookups retain findings and name
/// unchecked references; a wholly unavailable check is an explicit skip.
pub(super) fn shipped_issues_check(
    tasks: &[crate::types::Task],
    default_repo: Option<&str>,
    states: &dyn crate::issue_reconcile::IssueStates,
    tag_containing: &dyn Fn(&str) -> Option<String>,
) -> Check {
    const NAME: &str = "release-tagged issues";
    let Some(repo) = default_repo else {
        return Check::new(
            NAME,
            CheckStatus::Info,
            "skipped: no GitHub repository resolved for this project",
        );
    };
    let report = match crate::issue_reconcile::shipped_open_issues(
        tasks,
        Some(repo),
        states,
        tag_containing,
    ) {
        Ok(report) => report,
        Err(error) => {
            return Check::new(
                NAME,
                CheckStatus::Info,
                format!("skipped: could not list open issues ({error})"),
            );
        }
    };
    let default_ref_prefix = format!("{repo}#");
    let default_lookup_failed = report.unchecked.iter().any(|reference| {
        reference
            .get(..default_ref_prefix.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&default_ref_prefix))
    });
    let mut check = if report.shipped.is_empty() {
        // An empty shipped list only proves absence in repositories whose
        // lookups succeeded; don't attribute it to an unchecked default repo.
        let message = if default_lookup_failed {
            "no open issue in the checked repositories has all of its referencing task deliveries in local release tags"
                .to_string()
        } else {
            format!("no open {repo} issue has all of its referencing task deliveries in local release tags")
        };
        Check::new(
            NAME,
            CheckStatus::Ok,
            message,
        )
    } else {
        Check::new(
            NAME,
            CheckStatus::Warning,
            format!(
                "{} open issue(s) whose referencing task deliveries are all in local release tags; close them with the \
                 release version: {}",
                report.shipped.len(),
                report
                    .shipped
                    .iter()
                    .map(|item| format!(
                        "{} ({})",
                        item.issue,
                        item.tasks
                            .iter()
                            .map(|(task, tag)| format!("{task} in {tag}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        )
    };
    if !report.unchecked.is_empty() {
        check.status = CheckStatus::Warning;
        check.message.push_str(&format!(
            "; could not check: {}",
            report.unchecked.join("; ")
        ));
    }
    check
}

/// Report the effective destinations and distinguish an inferred project
/// repository from an explicit setting. This check never writes config.
pub(super) fn issue_repositories_check(config: &Config, cas_root: &Path) -> Check {
    let repos = config.issue_repo_registry_for_project(cas_root);
    let configured = config.issue_repo_registry().project.is_some();
    let project = if configured {
        format!("project={}", repos.project.as_deref().unwrap_or_default())
    } else if let Some(repo) = &repos.project {
        format!("issues.repo unset; resolved from origin {repo}")
    } else {
        "issues.repo unset; no usable GitHub origin; set `cas config set issues.repo owner/repo`"
            .to_string()
    };
    Check::new(
        "issue repositories",
        if configured {
            CheckStatus::Ok
        } else {
            CheckStatus::Warning
        },
        format!(
            "{project} | cassy={} | violet={} | cloud={}",
            repos.cassy, repos.violet, repos.cloud,
        ),
    )
}

/// A moved origin is diagnostic, never an automatic remote rewrite.
pub(super) fn github_origin_check(project: &Path) -> Option<Check> {
    let timeout = Duration::from_secs(5);
    let origin = match crate::github_repo::origin_slug(project, timeout) {
        Ok(Some(origin)) => origin,
        Ok(None) => return None,
        Err(error) => return Some(Check::new("GitHub origin", CheckStatus::Warning, error)),
    };
    let binary = crate::github_repo::gh_binary();
    Some(
        match crate::github_repo::repository_health(&origin, project, &binary, timeout) {
            Ok((repo, queue)) if !repo.origin.eq_ignore_ascii_case(&repo.canonical) => {
                Check::new("GitHub origin", CheckStatus::Warning, {
                    let url = format!("https://github.com/{}.git", repo.canonical);
                    let remedy = crate::worktree::GitOperations::git_remedies([&[
                        "remote", "set-url", "origin", &url,
                    ]])
                    .map(|[command]| command)
                    .unwrap_or_else(|refusal| refusal);
                    format!(
                        "origin repository moved: {} -> {}; CI uses the canonical repository. {}. Run:\n{remedy}",
                        repo.origin, repo.canonical, queue.message
                    )
                })
            }
            Ok((repo, queue)) => Check::new(
                "GitHub origin",
                if queue.warning { CheckStatus::Warning } else { CheckStatus::Ok },
                format!("origin repository is current: {}; {}", repo.canonical, queue.message),
            ),
            Err(error) => Check::new(
                "GitHub origin",
                CheckStatus::Warning,
                format!("origin repository could not be checked: {error}. Run `cas doctor` after GitHub access recovers"),
            ),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    use super::super::report::serialize_checks;

    fn healthy_github_fixture(slug: &str) -> serde_json::Value {
        let mut value: serde_json::Value = serde_json::from_str(include_str!("../../../tests/fixtures/merge-queue-health.json")).unwrap();
        value["data"]["repository"]["nameWithOwner"] = slug.into();
        value["data"]["repository"]["defaultBranchRef"]["rules"]["nodes"][0]["parameters"]["maxEntriesToBuild"] = 5.into();
        value["data"]["repository"]["defaultBranchRef"]["rules"]["nodes"][0]["parameters"]["maxEntriesToMerge"] = 1.into();
        value
    }

    #[cfg(unix)]
    #[test]
    fn github_origin_doctor_warns_on_move_and_preserves_json_remedy_cas_28c8() {
        let mut env = crate::test_env_guard::TestEnvGuard::new();
        let temp = TempDir::new().unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "remote",
                "add",
                "origin",
                "https://github.com/pippenz/cas.git",
            ],
            vec![
                "remote",
                "add",
                "upstream",
                "https://github.com/codingagentsystem/cas.git",
            ],
        ] {
            assert!(
                crate::bounded_process::Command::new("git")
                    .current_dir(temp.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let gh = temp.path().join("gh");
        crate::test_paths::warm_stub(
            &gh,
            &format!("#!/bin/sh\nprintf '%s' '{}'\n", healthy_github_fixture("Richards-LLC/cassy")),
        );
        env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
        let check = github_origin_check(temp.path()).unwrap();
        assert!(matches!(check.status, CheckStatus::Warning));

        let json = serialize_checks(&[check], &[]);
        assert_eq!(json[0]["group"], "integrations");
        assert_eq!(json[0]["status"], "warning");
        assert_eq!(
            json[0]["remediation"],
            "Run:\ngit remote set-url origin 'https://github.com/Richards-LLC/cassy.git'"
        );
        crate::test_paths::warm_stub(
            &gh,
            &format!("#!/bin/sh\nprintf '%s' '{}'\n", healthy_github_fixture("Pippenz/Cas")),
        );
        assert!(matches!(
            github_origin_check(temp.path()).unwrap().status,
            CheckStatus::Ok
        ));
        crate::test_paths::warm_stub(&gh, "#!/bin/sh\nexit 1\n");
        let unavailable = github_origin_check(temp.path()).unwrap();
        assert!(matches!(unavailable.status, CheckStatus::Warning));

        let empty = TempDir::new().unwrap();
        assert!(github_origin_check(empty.path()).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn github_queue_drift_is_report_only_with_one_read_cas_e47b() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = TempDir::new().unwrap();
        for args in [vec!["init", "-q"], vec!["remote", "add", "origin", "https://github.com/acme/repo.git"]] {
            assert!(crate::bounded_process::Command::new("git").current_dir(temp.path()).args(args).status().unwrap().success());
        }
        let gh = temp.path().join("gh");
        let response = temp.path().join("response.json");
        let log = temp.path().join("calls");
        let fixture: serde_json::Value = serde_json::from_str(include_str!("../../../tests/fixtures/merge-queue-health.json")).unwrap();
        crate::test_paths::warm_stub(&gh, &format!("#!/bin/sh\nprintf '%s %s %s\\n' \"$1\" \"$2\" \"$3\" >> '{}'\ncat '{}'\n", log.display(), response.display()));
        env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
        for (limits, warning) in [(Some((1, 1, "ALLGREEN")), true), (Some((5, 5, "ALLGREEN")), true), (Some((8, 5, "HEADGREEN")), true), (Some((5, 1, "ALLGREEN")), false), (None, false)] {
            let mut value = fixture.clone();
            if let Some((build, merge, grouping)) = limits {
                value["data"]["repository"]["defaultBranchRef"]["rules"]["nodes"][0]["parameters"] = serde_json::json!({"maxEntriesToBuild":build,"maxEntriesToMerge":merge,"groupingStrategy":grouping});
            } else {
                value["data"]["repository"]["defaultBranchRef"]["rules"]["nodes"] = serde_json::json!([]);
            }
            fs::write(&response, serde_json::to_vec(&value).unwrap()).unwrap();
            fs::write(&log, "").unwrap();
            let check = github_origin_check(temp.path()).unwrap();
            assert_eq!(matches!(check.status, CheckStatus::Warning), warning, "{}", check.message);

            if warning {
                let rendered = serialize_checks(&[check], &[]);
                assert!(rendered[0]["remediation"].as_str().unwrap().contains("gh api -X PUT repos/acme/repo/rulesets/42"));
            }
            let calls = fs::read_to_string(&log).unwrap();
            assert_eq!(calls.lines().count(), 1, "{calls}");
            assert!(!calls.contains("PUT"), "report must never mutate: {calls}");
        }
        crate::test_paths::warm_stub(&gh, "#!/bin/sh\necho 'API rate limit exceeded: fixture-secret' >&2\nexit 1\n");
        let check = github_origin_check(temp.path()).unwrap();
        assert!(matches!(check.status, CheckStatus::Warning));

        assert!(!check.message.contains("fixture-secret"));
    }

    /// cas-dd56 item 4: the doctor row names open issues whose fixes have
    /// shipped, and reports an offline `gh` as a skip rather than "none".
    #[test]
    fn shipped_issues_doctor_row_lists_open_issues_whose_fixes_shipped_cas_dd56() {
        struct States(Result<std::collections::HashSet<u64>, String>);
        impl crate::issue_reconcile::IssueStates for States {
            fn open_issues(&self, repo: &str) -> Result<std::collections::HashSet<u64>, String> {
                if repo.starts_with("broken/") {
                    return Err("repository unavailable".into());
                }
                self.0.clone()
            }
        }
        let mut shipped = crate::types::Task::new("cas-ship".into(), "GH #1158: fix".into());
        shipped.status = crate::types::TaskStatus::Closed;
        shipped.deliverables.factory_branch_anchor = Some("aaa111".into());
        let mut unshipped = crate::types::Task::new("cas-open".into(), "GH #1170: fix".into());
        unshipped.status = crate::types::TaskStatus::Closed;
        unshipped.deliverables.factory_branch_anchor = Some("ccc333".into());
        let tasks = vec![shipped, unshipped];
        let tags = |sha: &str| (sha == "aaa111").then(|| "v3.50.0".to_string());
        let repo = Some("Richards-LLC/cassy");

        let check = shipped_issues_check(&tasks, repo, &States(Ok([1158, 1170].into())), &tags);
        assert!(check.name == "release-tagged issues",
            "tag containment does not prove publication or installation: {}: {}", check.name, check.message);
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );

        assert!(!check.message.contains("#1170"), "{}", check.message);

        let check = shipped_issues_check(&tasks, repo, &States(Ok([1170].into())), &tags);
        assert!(matches!(check.status, CheckStatus::Ok), "{}", check.message);

        let upstream_error = "gh: offline";
        let check = shipped_issues_check(&tasks, repo, &States(Err(upstream_error.into())), &tags);
        assert!(
            matches!(check.status, CheckStatus::Info),
            "{}",
            check.message
        );
        assert!(check.message.contains(upstream_error), "{}", check.message);

        let check = shipped_issues_check(&tasks, None, &States(Ok([1158].into())), &tags);

        struct DefaultUnavailable;
        impl crate::issue_reconcile::IssueStates for DefaultUnavailable {
            fn open_issues(&self, repo: &str) -> Result<std::collections::HashSet<u64>, String> {
                if repo.eq_ignore_ascii_case("Richards-LLC/cassy") {
                    Err("default repository unavailable".into())
                } else {
                    Ok(std::collections::HashSet::new())
                }
            }
        }
        let mut foreign = crate::types::Task::new(
            "cas-foreign".into(),
            "foreign/repo#42: fix".into(),
        );
        foreign.status = crate::types::TaskStatus::Closed;
        foreign.deliverables.factory_branch_anchor = Some("bbb222".into());
        let check = shipped_issues_check(&[tasks[0].clone(), foreign], repo, &DefaultUnavailable, &tags);
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );
        assert!(check.message.contains("Richards-LLC/cassy#1158"));

        let mut mixed = tasks.clone();
        mixed.push(crate::types::Task::new(
            "cas-bad".into(),
            "broken/repo#9, broken/repo#10, broken/repo#11: fix".into(),
        ));
        // Earlier invalid repos fill the lookup cap; another proves omitted counts.
        for (id, title) in [
            ("cas-bada", "broken/a#1"),
            ("cas-badb", "broken/b#2"),
            ("cas-badz", "broken/z#3"),
        ] {
            mixed.push(crate::types::Task::new(id.into(), title.into()));
        }
        let check = shipped_issues_check(&mixed, repo, &States(Ok([1158].into())), &tags);
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );

        assert!(check.message.contains("broken/repo#9"));

        assert_eq!(
            check.message.matches("broken/repo#").count(),
            1,
            "{}",
            check.message
        );

        let check = shipped_issues_check(&mixed, repo, &States(Ok([].into())), &tags);
        assert!(
            matches!(check.status, CheckStatus::Warning),
            "{}",
            check.message
        );
        assert!(check.message.contains("broken/repo#9"));
    }

    #[test]
    fn doctor_names_unset_issue_repo_and_local_origin_cas_f398() {
        let _env = crate::test_env_guard::TestEnvGuard::new();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".cas");
        fs::create_dir(&root).unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "remote",
                "add",
                "origin",
                "https://github.com/Richards-LLC/violet_ps.git",
            ],
        ] {
            assert!(
                crate::bounded_process::Command::new("git")
                    .current_dir(temp.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let check = issue_repositories_check(&Config::default(), &root);
        assert!(matches!(check.status, CheckStatus::Warning));

        assert!(!root.join("config.toml").exists());
    }

    #[test]
    fn issue_repository_doctor_row_warns_when_project_is_unset() {
        let temp = tempfile::tempdir().unwrap();
        let check = issue_repositories_check(&Config::default(), temp.path());
        assert_eq!(check.name, "issue repositories");
        assert!(matches!(check.status, CheckStatus::Warning));

        assert!(check.message.contains("cassy=Richards-LLC/cassy"));
        assert!(check.message.contains("violet=Richards-LLC/violet_ps"));
        assert!(
            check
                .message
                .contains("cloud=Richards-LLC/petra-stella-cloud")
        );
    }

    #[test]
    fn issue_repository_doctor_explicit_override_is_healthy_cas_f398() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.set("issues.repo", "example/explicit").unwrap();
        let check = issue_repositories_check(&config, temp.path());
        assert!(matches!(check.status, CheckStatus::Ok));
        assert!(check.message.contains("project=example/explicit"));
    }

    #[test]
    fn lesson_recurrence_row_warns_when_the_latest_release_repeated_a_lesson() {
        let run = |json: &str| serde_json::from_str(json).unwrap();
        let runs = [
            run(r#"{"version":"9.98.0","rescues":4,"recurrences":2,"rate":0.5,"classes":["scratch-base","version-literals"]}"#),
            run(r#"{"version":"9.97.1","rescues":2,"recurrences":0,"rate":0.0,"classes":[]}"#),
        ];
        let check = lesson_recurrence_check(&runs).unwrap();
        assert!(matches!(check.status, CheckStatus::Warning));

        assert!(lesson_recurrence_check(&[]).is_none());
    }
}
