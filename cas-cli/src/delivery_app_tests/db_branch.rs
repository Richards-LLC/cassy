//! `db_branch` through the `cas` application: the Neon project binding is
//! read from the generated skill file by the application's integration
//! parser.

use std::path::Path;

use chrono::Utc;

use crate::db_branch::test_support::{StubNeon, binding, neon, setup};
use crate::db_branch::*;

#[test]
fn project_binding_reads_the_generated_skill_file() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let tmp = tempfile::tempdir().unwrap();
    assert!(project_binding(tmp.path()).is_err(), "no skill file records no project");
    let dir = tmp.path().join(".claude/skills/neon-database");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "# Neon\n\n<!-- keep neon-ids -->\n| | Value |\n|--|--|\n| **org_id** | `org-1` |\n| **projectId** | `proj-1` |\n| **databaseName** | `neondb` |\n| **production branchId** | `br-prod` (name: `main`) |\n| **staging branchId** | `br-staging` (name: `staging`) |\n<!-- /keep neon-ids -->\n",
    )
    .unwrap();
    let binding = project_binding(tmp.path()).unwrap();
    assert_eq!(binding.project_id, "proj-1");
    assert!(
        binding
            .labels
            .contains(&("staging".to_string(), "br-staging".to_string()))
    );
    assert!(
        binding
            .labels
            .contains(&("production".to_string(), "br-prod".to_string()))
    );
}

/// Write the generated Neon skill file's id block with the given branch rows.
fn write_neon_skill(root: &Path, branch_rows: &str) {
    let skill = root.join(".claude/skills/neon-database");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        format!("<!-- keep neon-ids -->\n| **org_id** | `org-1` |\n| **projectId** | `proj-1` |\n| **databaseName** | `neondb` |\n{branch_rows}<!-- /keep neon-ids -->\n"),
    )
    .unwrap();
}

const PRODUCTION_ROW: &str = "| **production branchId** | `br-prod` (name: `main`) |\n";
const TASK: &str = "cas-t1";

fn production_login() -> ReadonlyRecord {
    ReadonlyRecord {
        project_id: "proj-1".into(),
        branch_id: "br-prod".into(),
        url: "postgresql://cas_readonly_0a1b2c3d:pw1@ep-x.neon.tech/neondb?sslmode=require".into(),
        created_at: Utc::now(),
    }
}

#[test]
fn the_start_line_hands_over_a_private_git_excluded_env_file_for_a_production_project_only() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (tmp, cas_root, worktree) = setup();
    let record = production_login();
    let start_line = || readonly_start_line(tmp.path(), &cas_root, &worktree, TASK);
    assert_eq!(start_line(), None, "a project that records no Neon project gets no line");
    write_neon_skill(tmp.path(), PRODUCTION_ROW);
    save_readonly(&cas_root, &record).unwrap();

    let line = start_line().expect("a production project with a recorded login");
    let env = worktree.join(READONLY_ENV_FILE);
    assert!(line.contains(&env.display().to_string()) && line.contains("$CAS_PROD_RO_URL"), "{line}");
    let sourced = crate::bounded_process::Command::new("sh")
        .args(["-c", ". \"$1\"; test \"$CAS_PROD_RO_URL\" = \"$2\"", "sh"])
        .arg(&env)
        .arg(&record.url)
        .status()
        .unwrap();
    assert!(sourced.success());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&env).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let ignored = crate::bounded_process::Command::new("git")
        .args(["check-ignore", "-q", READONLY_ENV_FILE])
        .current_dir(&worktree)
        .status()
        .unwrap();
    assert!(ignored.success(), "{READONLY_ENV_FILE} must be git-ignored");
}

/// cas-f205 (2): a cached login is handed over only when the project's explicit
/// production branch is the one it was made for.
#[test]
fn a_cached_login_is_not_handed_over_without_a_matching_explicit_production_branch() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (tmp, cas_root, worktree) = setup();
    save_readonly(&cas_root, &production_login()).unwrap();
    let env = worktree.join(READONLY_ENV_FILE);
    let handed_over = |line: Option<String>| {
        line.is_some_and(|line| line.contains(READONLY_ENV_VAR)) || env.exists()
    };
    let start_line = || readonly_start_line(tmp.path(), &cas_root, &worktree, TASK);

    // A project that records only a staging branch gets no line and no file, whatever is cached.
    write_neon_skill(tmp.path(), "| **staging branchId** | `br-prod` (name: `staging`) |\n");
    assert_eq!(start_line(), None);
    assert!(!env.exists());
    assert!(!readonly_due(load_readonly(&cas_root).as_ref(), &project_binding(tmp.path()).unwrap()));

    // A login made for another production branch, or another project, is not this project's.
    write_neon_skill(tmp.path(), "| **production branchId** | `br-new` (name: `main`) |\n");
    assert!(!handed_over(start_line()), "another production branch");
    save_readonly(&cas_root, &ReadonlyRecord { project_id: "proj-2".into(), ..production_login() }).unwrap();
    write_neon_skill(tmp.path(), PRODUCTION_ROW);
    assert!(!handed_over(start_line()), "another project");

    // The matching login is handed over.
    save_readonly(&cas_root, &production_login()).unwrap();
    assert!(handed_over(start_line()));
}

/// cas-f205 (3): a worker that starts before the login exists is told, and the
/// next start of the same task hands the login over with no supervisor request.
#[test]
fn a_start_before_the_login_exists_says_so_and_a_restart_picks_it_up() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (tmp, cas_root, worktree) = setup();
    write_neon_skill(tmp.path(), PRODUCTION_ROW);
    let env = worktree.join(READONLY_ENV_FILE);
    let start_line = || readonly_start_line(tmp.path(), &cas_root, &worktree, TASK).expect("a production project always gets a line");

    let waiting = start_line();
    assert!(waiting.contains(TASK), "the line names the task to start again: {waiting}");
    assert!(!waiting.contains(READONLY_ENV_VAR) && !env.exists(), "nothing is handed over before the login exists");

    save_readonly(&cas_root, &production_login()).unwrap();
    let ready = start_line();
    assert!(ready.contains(READONLY_ENV_VAR) && env.exists());
}

const DEV_ROWS: &str = "| **production branchId** | `br-prod` (name: `main`) |\n| **dev branchId** | `br-dev` (name: `dev`) |\n";

/// cas-1163: a task start asks for one branch, the supervisor makes it from
/// `dev`, a repeat start or a repeat request makes no second one, and the
/// close teardown deletes it. A project with no non-production parent is left
/// alone, and so is a task that already ended.
#[tokio::test]
async fn a_task_start_gets_one_dev_branch_that_the_close_teardown_deletes() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (tmp, cas_root, worktree) = setup();
    let neon = neon();
    let fulfil_all = |ended: &'static str| {
        let (neon, cas_root, worktree) = (&neon, &cas_root, &worktree);
        async move { fulfil(neon, cas_root, |id| id == ended, |_| Ok(worktree.clone()), Utc::now()).await }
    };
    let request = |task: &str| requests_dir(&cas_root).join(task);

    assert_eq!(auto_start_line(tmp.path(), &cas_root, TASK), None, "no Neon project recorded");
    write_neon_skill(tmp.path(), PRODUCTION_ROW);
    assert_eq!(auto_start_line(tmp.path(), &cas_root, TASK), None, "production only has no parent to copy");
    assert!(!request(TASK).exists());

    write_neon_skill(tmp.path(), DEV_ROWS);
    assert!(auto_start_line(tmp.path(), &cas_root, TASK).is_some());
    assert!(request(TASK).exists());
    let made = fulfil_all("").await;
    assert!(made.len() == 1 && made[0].1.is_ok(), "{made:?}");
    assert!(!request(TASK).exists(), "a handled request is removed");
    assert_eq!(*neon.created.lock().unwrap(), vec![(branch_name(TASK, 1), "br-dev".to_string())]);
    assert!(worktree.join(ENV_FILE).is_file());

    // A repeat start names the env file and asks for nothing; a request left
    // over from before the branch existed makes no second branch.
    assert!(auto_start_line(tmp.path(), &cas_root, TASK).unwrap().contains(ENV_FILE));
    assert!(!request(TASK).exists());
    std::fs::write(request(TASK), "").unwrap();
    assert!(fulfil_all("").await.is_empty());
    assert_eq!(neon.created.lock().unwrap().len(), 1);

    // An ended task is not given a branch.
    std::fs::write(request("cas-gone"), "").unwrap();
    assert!(fulfil_all("cas-gone").await.is_empty());
    assert_eq!(neon.created.lock().unwrap().len(), 1);

    let report = teardown(&neon, &cas_root, TASK, |_| true, Utc::now()).await.unwrap();
    assert_eq!(report.deleted.len(), 1);
    assert!(!worktree.join(ENV_FILE).exists());
    assert_eq!(auto_start_line(tmp.path(), &cas_root, TASK), None, "a deleted branch is not made again");
    assert!(!request(TASK).exists());
}

/// cas-878f (domdms): the supervisor could not remake a read-only login recorded on the shared
/// `cas_readonly` role. Once that role exists the branch has two roles, and this neonctl refuses
/// to choose between them, so every attempt failed before it reached the database and workers
/// were told to wait forever. Replayed with a fake neonctl that behaves the same way.
#[cfg(unix)]
#[tokio::test]
async fn cas_878f_a_shared_role_login_is_remade_though_neonctl_cannot_pick_between_two_roles() {
    use std::os::unix::fs::PermissionsExt as _;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (tmp, cas_root, worktree) = setup();
    let program = tmp.path().join("neonctl");
    std::fs::write(
        &program,
        r#"#!/usr/bin/env python3
import json, sys
argv = sys.argv[1:]
roles = ["cas_readonly", "neondb_owner"]
if argv[:2] == ["roles", "list"]:
    print(json.dumps([{"name": role, "branch_id": "br-prod"} for role in roles]))
elif argv[0] == "connection-string" and "--role-name" in argv:
    print("postgresql://%s:ownerpw@ep-x.neon.tech/neondb?sslmode=require" % argv[argv.index("--role-name") + 1])
elif argv[0] == "connection-string":
    sys.stderr.write("ERROR: Multiple roles found for the branch, please provide one with the --role-name option: " + ", ".join(roles) + "\n")
    sys.exit(1)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let api = StubNeon { via_neonctl: Some(NeonCli { program, api_key: Some("napi_key".into()) }), ..neon() };

    write_neon_skill(tmp.path(), PRODUCTION_ROW);
    let shared = ReadonlyRecord {
        url: "postgresql://cas_readonly:old@ep-x.neon.tech/neondb?sslmode=require".into(),
        ..production_login()
    };
    save_readonly(&cas_root, &shared).unwrap();
    let env = worktree.join(READONLY_ENV_FILE);
    let start_line = || readonly_start_line(tmp.path(), &cas_root, &worktree, TASK).expect("a production project always gets a line");
    assert!(!start_line().contains(READONLY_ENV_VAR) && !env.exists(), "the shared role is not handed over");
    assert!(readonly_due(load_readonly(&cas_root).as_ref(), &project_binding(tmp.path()).unwrap()));

    provision_readonly(&api, &cas_root, &binding(), Utc::now()).await.unwrap();

    let ran = api.sql.lock().unwrap().clone();
    assert_eq!(ran.len(), 1);
    let owner = url::Url::parse(&ran[0].0).unwrap();
    assert_eq!(owner.username(), "neondb_owner", "the script runs as the owner, not a read-only role");
    assert!(start_line().contains(READONLY_ENV_VAR) && env.exists(), "the next start hands the new login over");
}
