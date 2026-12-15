//! Managed project files, projections, and commits.

use std::path::Path;
use std::time::Duration;

use super::{Check, CheckStatus};

pub(super) fn root_projection_check(root: &Path) -> Check {
    let mut stale = 0;
    for (harness, dir) in [
        (cas_mux::SupervisorCli::Claude, ".claude"),
        (cas_mux::SupervisorCli::Codex, ".codex"),
        (cas_mux::SupervisorCli::Grok, ".grok"),
    ] {
        if !root.join(dir).is_dir() {
            continue;
        }
        match crate::builtins::preview_all_builtins_for_project(harness, root) {
            Ok(changes) => stale += changes.len(),
            Err(error) => {
                return Check::new(
                    "root projections",
                    CheckStatus::Warning,
                    format!("cannot inspect {dir}: {error}"),
                );
            }
        }
    }
    if stale == 0 { Check::new("root projections", CheckStatus::Ok, "managed projections are current") }
    else { Check::new("root projections", CheckStatus::Warning, format!("{stale} stale projection file(s); run `cas doctor --fix`")) }
}

pub(super) fn root_projection_autofix(root: &Path) -> Option<Check> {
    if !matches!(root_projection_check(root).status, CheckStatus::Warning) { return None; }
    let mut updated = 0;
    for (harness, dir) in [(cas_mux::SupervisorCli::Claude, ".claude"), (cas_mux::SupervisorCli::Codex, ".codex"), (cas_mux::SupervisorCli::Grok, ".grok")] {
        if root.join(dir).is_dir() { if let Ok(result) = crate::builtins::sync_all_builtins_for_project(harness, root) { updated += result.total_updated(); } }
    }
    Some(Check::new("auto-fix", CheckStatus::Ok, format!("fixed: root projections — regenerated {updated} file(s)")))
}

pub(super) fn managed_file_drift_check(root: &Path) -> Check {
    let harnesses = crate::cli::project_files::harnesses(root);
    match crate::cli::project_files::drift(root, &harnesses) {
        Ok(0) => Check::new(
            "managed file drift",
            CheckStatus::Ok,
            "managed project files are current",
        ),
        Ok(count) => Check::new(
            "managed file drift",
            CheckStatus::Warning,
            format!("{count} managed file drift item(s); run `cas update`"),
        ),
        Err(error) => Check::new(
            "managed file drift",
            CheckStatus::Warning,
            format!("managed file conflict: {error}; run `cas update`"),
        ),
    }
}

pub(super) fn managed_commits_check(root: &Path) -> Option<Check> {
    let git = crate::worktree::GitOperations::new(root.to_path_buf());
    let branch = git.detect_default_branch();
    let mut command = crate::bounded_process::Command::new("git");
    command.current_dir(root).args([
        "for-each-ref", "--format=%(upstream)", &format!("refs/heads/{branch}"),
    ]);
    let output = crate::worktree::GitOperations::run_command_bounded(command, Duration::from_secs(2)).ok()?;
    if !output.status.success() { return None; }
    let upstream = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if upstream.is_empty() { return None; }
    let mut command = crate::bounded_process::Command::new("git");
    command.current_dir(root).args(["show-ref", "--verify", "--quiet", &upstream]);
    // A deleted configured upstream cannot establish unpublished local work.
    // Other inspection failures retain the diagnostic below.
    if crate::worktree::GitOperations::run_command_bounded(command, Duration::from_secs(2))
        .is_ok_and(|output| output.status.code() == Some(1)) { return None; }
    let commits = match git.reconcile_commits_ahead(&format!("refs/heads/{branch}"), &upstream) {
        Ok(commits) => commits,
        Err(_) => return Some(Check::new("managed commits", CheckStatus::Warning, "Could not inspect default-branch publication; review its Git upstream")),
    };
    if commits.count == 0 { return None; }
    let branch = crate::worktree::GitOperations::visible_git_label(&branch);
    let upstream = crate::worktree::GitOperations::visible_git_label(
        upstream.strip_prefix("refs/remotes/").or_else(|| upstream.strip_prefix("refs/heads/")).unwrap_or(&upstream)
    );
    Some(Check::new("managed commits", CheckStatus::Warning, format!(
        "{} local-only reconcile commit(s): {branch} ahead of {upstream}. Review and push to origin, then open a PR.", commits.count,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use super::super::report::serialize_checks;

    #[test]
    fn doctor_finds_local_reconcile_commits_on_default_upstream_cas_3b812() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let repo = env.home().join("repo");
        fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = crate::bounded_process::Command::new("git").current_dir(&repo).args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        git(&["init", "-q", "--initial-branch=main"]);
        git(&["config", "user.name", "Fixture"]);
        git(&["config", "user.email", "fixture@example.test"]);
        git(&["-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "baseline"]);
        git(&["remote", "add", "origin", "./no-network-needed"]);
        git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(&["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
        git(&["branch", "--set-upstream-to=origin/main", "main"]);
        assert!(managed_commits_check(&repo).is_none());
        // A same-subject human commit is not a Cassy-authored repair.
        git(&["-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "chore(cassy): reconcile managed project files"]);
        assert!(managed_commits_check(&repo).is_none());
        git(&["-c", "commit.gpgsign=false", "-c", "user.name=Cassy", "-c", "user.email=cassy@localhost", "commit", "--allow-empty", "-qm", "chore(cassy): reconcile managed project files"]);
        git(&["-c", "commit.gpgsign=false", "-c", "user.name=Cassy", "-c", "user.email=cassy@localhost", "commit", "--allow-empty", "-qm", crate::worktree::git::MANAGED_SYNC_SUBJECT]);
        let main = git(&["rev-parse", "main"]);
        git(&["checkout", "-qb", "factory/probe", "origin/main"]);
        // Diagnose local main even when the worker checkout itself is aligned.
        let check = managed_commits_check(&repo).expect("unpublished reconcile commit needs a finding");
        assert!(matches!(check.status, CheckStatus::Warning), "{}", check.message);
        let json = serialize_checks(&[check], &[]);
        assert_eq!(json[0]["status"], "warning");
        assert_eq!(json[0]["group"], "config");
        let message = json[0]["message"].as_str().unwrap();
        assert!(message.contains("2") && message.contains("main") && message.contains("origin/main") && message.contains("reconcile"), "{message}");
        let remedy = json[0]["remediation"].as_str().expect("action belongs in remediation");
        assert!(remedy.contains("origin") && remedy.contains("PR"), "{remedy}");
        assert_eq!(git(&["rev-parse", "main"]), main, "doctor must not move local history");
        git(&["update-ref", "refs/remotes/origin/main", &main]);
        assert!(managed_commits_check(&repo).is_none(), "published repairs are no longer pending");
        git(&["update-ref", "-d", "refs/remotes/origin/main"]);
        assert!(managed_commits_check(&repo).is_none(), "deleted configured upstream is not proof of an unpushed repair");
        git(&["config", "--unset", "branch.main.remote"]);
        git(&["config", "--unset", "branch.main.merge"]);
        assert!(managed_commits_check(&repo).is_none(), "no upstream is not proof of an unpushed repair");
    }
}
