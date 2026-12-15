//! `issue_reconcile` through the `cas` application: the release inventory and
//! close evidence it resolves come from the application's hooks.

use crate::bounded_process::Command;
use crate::github_issue_attach::GH_BIN_ENV;
use crate::issue_reconcile::*;
use cas_types::{Task, TaskStatus};
use std::collections::BTreeMap;

fn task(id: &str, status: TaskStatus, title: &str) -> Task {
    let mut task = Task::new(id.into(), title.into());
    task.status = status;
    task
}

/// GH #1830 (v4.16 closeout): a task's contextual external_ref to a
/// third-party issue reached `gh issue close actions/runner-images#15296`.
#[test]
fn release_closeout_writes_only_to_configured_issue_repositories() {
    use cas_types::{FactoryBranchStart, WorkTarget};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = env.home().join("release");
    std::fs::create_dir_all(&repo).unwrap();
    let root = crate::store::init_cas_dir(&repo).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", &repo);
    std::fs::write(root.join("config.toml"),
        "[project]\ncanonical_id='issue-fixture'\n[issues]\nrepo='example/issue-fixture'\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.test"]);
    git(&["remote", "add", "origin", "https://github.com/example/issue-fixture.git"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(&["add", ".gitignore"]);
    git(&["commit", "-m", "release"]);
    let published = git(&["rev-parse", "HEAD"]);
    let log = env.home().join("gh.log");
    let gh = env.home().join("gh");
    // cas-f162: the first close of #7 hangs, as every close did on v4.22,
    // and #110 fails every attempt until the flag is lifted. The fake keeps
    // GitHub's state, so a second closeout pass sees what the first closed.
    let hung = env.home().join("close-7-hung");
    let broken = env.home().join("close-110-broken");
    let closed = env.home().join("closed-issues");
    std::fs::write(&broken, "").unwrap();
    let candidates: Vec<String> = [7, 9, 15296].into_iter().chain(101..=125).map(|n| n.to_string()).collect();
    let script = r#"#!/bin/sh
echo "$@" >> '@LOG@'
if [ "$2" = list ]; then
  out=""
  for n in @NUMBERS@; do grep -qx "$n" '@CLOSED@' 2>/dev/null || out="$out{\"number\":$n},"; done
  echo "[${out%,}]"
  exit 0
fi
if [ "$2" = close ]; then
  if [ "$3" = 7 ] && [ ! -e '@HUNG@' ]; then : > '@HUNG@'; sleep 30; fi
  if [ "$3" = 110 ] && [ -e '@BROKEN@' ]; then echo "HTTP 502" >&2; exit 1; fi
  echo "$3" >> '@CLOSED@'
fi
exit 0
"#
    .replace("@LOG@", &log.display().to_string())
    .replace("@CLOSED@", &closed.display().to_string())
    .replace("@HUNG@", &hung.display().to_string())
    .replace("@BROKEN@", &broken.display().to_string())
    .replace("@NUMBERS@", &candidates.join(" "));
    std::fs::write(&gh, script).unwrap();
    env.set("CAS_GH_CLOSE_CAP_MS", "300");
    env.set("CAS_GH_CLOSE_BACKOFF_MS", "0");
    std::fs::set_permissions(&gh, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    env.set(GH_BIN_ENV, &gh);

    let mut fix = task("cas-5eef", TaskStatus::Closed, "GH #7: release repair");
    fix.description = "Also routes Richards-LLC/violet_ps#9.".into();
    fix.external_ref = Some("https://github.com/actions/runner-images/issues/15296".into());
    fix.origin_project = Some("issue-fixture".into());
    fix.deliverables.factory_branch_anchor = Some(published.clone());
    fix.deliverables.factory_branch_start = Some(FactoryBranchStart {
        work_target: WorkTarget { repo_selector: "project:issue-fixture".into(), target_branch: "main".into() },
        branch: "factory/worker".into(), assignee: "worker".into(), base_sha: published.clone(),
    });
    let store = crate::store::open_task_store(&root).unwrap();
    store.add(&fix).unwrap();
    // One task cites at most five issues, so 25 more come from five tasks.
    let mut shipped = vec![fix.id.clone()];
    for (k, chunk) in (101..=125).collect::<Vec<u64>>().chunks(5).enumerate() {
        let mut bulk = task(&format!("cas-5ee{k}"), TaskStatus::Closed, &format!("GH #{}: bulk fix {k}", chunk[0]));
        bulk.description = format!("Also fixes {}.",
            chunk[1..].iter().map(|n| format!("example/issue-fixture#{n}")).collect::<Vec<_>>().join(", "));
        bulk.origin_project = fix.origin_project.clone();
        bulk.deliverables = fix.deliverables.clone();
        store.add(&bulk).unwrap();
        shipped.push(bulk.id.clone());
    }
    let scope = crate::qa_batch::ReleaseScope {
        project_id: "issue-fixture".into(), repository: "example/issue-fixture".into(),
        release_id: "v9.99.0".into(), reviewed_sha: published.clone(), final_release_sha: published,
        promotion_pr: None, release_tag: None, constituent_epic_ids: vec![],
        included_task_ids: shipped, no_code_members: BTreeMap::new(), proof_refs: vec![],
    };
    let inventory = crate::qa_batch::resolve_release_inventory(&root, &repo, &scope).unwrap();

    // Pass one: 28 referenced issues, one third-party. #110 exhausts its retries.
    let outcomes = reconcile_release_issues(&root, &repo, &inventory, &BTreeMap::new());
    let mut expected: BTreeMap<String, IssueAction> = BTreeMap::from([
        ("actions/runner-images#15296".into(), IssueAction::Skipped),
        ("Richards-LLC/violet_ps#9".into(), IssueAction::Closed),
        ("example/issue-fixture#7".into(), IssueAction::Closed),
    ]);
    expected.extend((101..=125).map(|n| (format!("example/issue-fixture#{n}"),
        if n == 110 { IssueAction::Failed } else { IssueAction::Closed })));
    let actions: BTreeMap<String, IssueAction> = outcomes.iter().map(|o| (o.issue.clone(), o.action.clone())).collect();
    assert_eq!(actions, expected, "{outcomes:?}");
    let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let observed_closures: i64 = db.query_row("SELECT count(DISTINCT json_extract(payload,'$.issue')) FROM efficiency_observations WHERE kind='issue_closed'", [], |r| r.get(0)).unwrap();
    assert_eq!(observed_closures, expected.values().filter(|a| **a == IssueAction::Closed).count() as i64);

    let pending: Vec<&IssueOutcome> = outcomes.iter().filter(|o| o.action == IssueAction::Failed).collect();
    assert_eq!(pending.len(), 1, "exactly the exhausted close is pending: {outcomes:?}");
    assert!(pending[0].comment_or_error.contains("example/issue-fixture#110"), "{}", pending[0].comment_or_error);
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(!calls.to_ascii_lowercase().contains("runner-images"), "{calls}");
    let attempts = |calls: &str, n: u32| calls.lines().filter(|line| line.starts_with(&format!("issue close {n} "))).count();
    assert_eq!(attempts(&calls, 7), 2, "the hung close is retried once and then succeeds: {calls}");
    assert_eq!(attempts(&calls, 110), 3, "a failing close is bounded at three attempts: {calls}");
    assert_eq!(attempts(&calls, 101), 1, "{calls}");

    // Pass two, after the fault is lifted: the pending issue closes, and
    // nothing already closed is touched again.
    std::fs::remove_file(&broken).unwrap();
    let outcomes = reconcile_release_issues(&root, &repo, &inventory, &BTreeMap::new());
    let actions: BTreeMap<String, IssueAction> = outcomes.iter().map(|o| (o.issue.clone(), o.action.clone())).collect();
    assert_eq!(actions.get("example/issue-fixture#110"), Some(&IssueAction::Closed), "{outcomes:?}");
    assert!(outcomes.iter().all(|o| o.action != IssueAction::Failed), "{outcomes:?}");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert_eq!(attempts(&calls, 110), 4, "{calls}");
    assert_eq!(attempts(&calls, 101), 1, "closed issues are not closed again: {calls}");
    assert_eq!(attempts(&calls, 7), 2, "{calls}");
}
