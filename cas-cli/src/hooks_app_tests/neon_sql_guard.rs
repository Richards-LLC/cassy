//! Hook tests from `crates/cas-hooks/src/handlers/handlers_tests/neon_sql_guard.rs` that need the `cas` application.

use crate::hooks::handlers::handle_pre_tool_use;
use cas_core::hooks::types::{HookInput, HookOutput};
use crate::hooks::handlers::handlers_events::neon_production_write_denial;
use std::path::Path;

fn input(
    tool: &str,
    tool_input: serde_json::Value,
    role: &str,
    cwd: &std::path::Path,
) -> HookInput {
    HookInput {
        session_id: "test-session".into(),
        cwd: cwd.display().to_string(),
        hook_event_name: "PreToolUse".into(),
        tool_name: Some(tool.into()),
        tool_input: Some(tool_input),
        agent_role: Some(role.into()),
        ..HookInput::default()
    }
}

fn deny_reason(out: &HookOutput) -> Option<String> {
    let value = serde_json::to_value(out.hook_specific_output.as_ref()?).ok()?;
    if value.get("permissionDecision")?.as_str()? != "deny" {
        return None;
    }
    value
        .get("permissionDecisionReason")
        .and_then(|reason| reason.as_str())
        .map(str::to_string)
}

fn repo_with_skill() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join(".claude/skills/neon-database");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "<!-- keep neon-ids -->\n| | Value |\n|--|--|\n| **org_id** | `org-1` |\n| **projectId** | `proj-1` |\n| **databaseName** | `neondb` |\n| **production branchId** | `br-prod` (name: `main`) |\n<!-- /keep neon-ids -->\n",
    )
    .unwrap();
    temp
}

#[test]
fn worker_reads_and_non_production_writes_pass_and_other_roles_are_untouched() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let repo = repo_with_skill();
    let cas_root = crate::store::init_cas_dir(repo.path()).unwrap();
    let mut config = crate::config::Config::load(&cas_root).unwrap_or_default();
    config.set("factory.worker_denied_mcp_tools", "").unwrap();
    config.save(&cas_root).unwrap();
    for (tool_input, role) in [
        (
            serde_json::json!({"projectId": "proj-1", "sql": "SELECT * FROM fixtures"}),
            "worker",
        ),
        (
            serde_json::json!({"projectId": "proj-1", "branchId": "br-qa-1700", "sql": "INSERT INTO fixtures VALUES (1)"}),
            "worker",
        ),
        (
            serde_json::json!({"projectId": "proj-1", "sql": "INSERT INTO fixtures VALUES (1)"}),
            "supervisor",
        ),
    ] {
        let out = handle_pre_tool_use(
            &input("mcp__neon__run_sql", tool_input.clone(), role, repo.path()),
            Some(&cas_root),
        )
        .unwrap();
        assert!(deny_reason(&out).is_none(), "{role} {tool_input}");
    }
}

#[test]
fn worker_write_without_branch_or_on_production_is_denied_naming_the_branch() {
    let _env = super::fixtures::home_env();
    let repo = repo_with_skill();
    let cas_root = crate::store::init_cas_dir(repo.path()).unwrap();
    let no_branch = input(
        "mcp__neon__run_sql",
        serde_json::json!({"projectId": "proj-1", "sql": "INSERT INTO fixtures VALUES (1)"}),
        "worker",
        repo.path(),
    );
    let default_reason =
        deny_reason(&handle_pre_tool_use(&no_branch, None).unwrap()).expect("default denied");

    let mut config = crate::config::Config::load(&cas_root).unwrap_or_default();
    config.set("factory.worker_denied_mcp_tools", "").unwrap();
    config.save(&cas_root).unwrap();

    let reason =
        deny_reason(&handle_pre_tool_use(&no_branch, Some(&cas_root)).unwrap()).expect("denied");

    let prod = input(
        "mcp__neon__run_sql_transaction",
        serde_json::json!({"projectId": "proj-1", "branchId": "br-prod", "sqlStatements": ["DELETE FROM fixtures"]}),
        "worker",
        repo.path(),
    );
    let reason =
        deny_reason(&handle_pre_tool_use(&prod, Some(&cas_root)).unwrap()).expect("denied");
    assert!(reason.contains(prod.tool_input.as_ref().unwrap()["branchId"].as_str().unwrap()), "{reason}");
}

fn skill(dir: &Path, project: &str, production: &str) {
    let path = dir.join(".claude/skills/neon-database");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(
        path.join("SKILL.md"),
        format!(
            "# Neon\n\n<!-- keep neon-ids -->\n| | Value |\n|--|--|\n| **org_id** | `org-1` |\n| **projectId** | `{project}` |\n| **databaseName** | `neondb` |\n| **production branchId** | `{production}` (name: `main`) |\n| **staging branchId** | `br-staging` (name: `staging`) |\n<!-- /keep neon-ids -->\n"
        ),
    )
    .unwrap();
}

#[test]
fn allows_reads_and_writes_to_other_branches() {
    let _env = super::fixtures::home_env();
    let temp = tempfile::tempdir().unwrap();
    skill(temp.path(), "proj-1", "br-prod");
    let roots = vec![temp.path().to_path_buf()];
    let tool = "mcp__neon__run_sql";
    for input in [
        serde_json::json!({"projectId": "proj-1", "sql": "SELECT count(*) FROM users"}),
        serde_json::json!({"projectId": "proj-1", "branchId": "br-staging", "sql": "INSERT INTO t VALUES (1)"}),
        serde_json::json!({"projectId": "proj-1", "branchId": "br-scratch-42", "sql": "DROP TABLE t"}),
        // A production id recorded for another project does not match this one.
        serde_json::json!({"projectId": "proj-2", "branchId": "br-prod", "sql": "INSERT INTO t VALUES (1)"}),
    ] {
        assert_eq!(
            neon_production_write_denial(tool, Some(&input), &roots),
            None,
            "{input}"
        );
    }
    // Other tools are not this guard's business.
    let describe = serde_json::json!({"sql": "DROP TABLE t"});
    assert_eq!(
        neon_production_write_denial("mcp__neon__describe_branch", Some(&describe), &roots),
        None
    );
    assert_eq!(
        neon_production_write_denial("Bash", Some(&describe), &roots),
        None
    );
}

#[test]
fn denies_production_writes_and_names_the_branch() {
    let _env = super::fixtures::home_env();
    let temp = tempfile::tempdir().unwrap();
    skill(temp.path(), "proj-1", "br-prod");
    let roots = vec![temp.path().to_path_buf()];
    let tool = "mcp__neon__run_sql";
    let no_branch =
        serde_json::json!({"projectId": "proj-1", "sql": "INSERT INTO t VALUES (1)"});
    let reason = neon_production_write_denial(tool, Some(&no_branch), &roots)
        .expect("no branchId writes are denied");

    // cas-90e8: the remedy is one a worker can take — a blocker message
    // to the supervisor, who owns db_branch_create — never a branch create.

    assert!(!reason.contains("create_branch"), "{reason}");

    let prod = serde_json::json!({"projectId": "proj-1", "branchId": "br-prod", "sql": "DELETE FROM t"});
    let reason = neon_production_write_denial(tool, Some(&prod), &roots)
        .expect("the recorded production branch is denied");
    assert!(
        reason.contains("`br-prod`")
            && reason.contains(".claude/skills/neon-database/SKILL.md"),
        "{reason}"
    );

    let main = serde_json::json!({"branchId": "main", "sql": "UPDATE t SET x = 1"});
    assert!(
        neon_production_write_denial(tool, Some(&main), &roots)
            .unwrap()
            .contains("`main`")
    );

    let transaction = serde_json::json!({"projectId": "proj-1", "sqlStatements": ["SELECT 1", "INSERT INTO t VALUES (2)"]});
    assert!(
        neon_production_write_denial(
            "mcp__neon__run_sql_transaction",
            Some(&transaction),
            &roots
        )
        .is_some()
    );
}
