//! Hook tests from `crates/cas-hooks/src/handlers/handlers_tests/worker_denied_tools.rs` that need the `cas` application.

use crate::config::Config;
use crate::hooks::handlers::handle_pre_tool_use;
use crate::test_env_guard::TestEnvGuard;
use crate::test_support::{pretool_blocked as blocked, pretool_warned as warned};
use cas_core::hooks::types::{HookInput, HookOutput};
use serde_json::{Value, json};

fn input(tool: &str, args: Value, cwd: &std::path::Path) -> HookInput {
    serde_json::from_value(json!({
        "session_id": "worker-denied-session",
        "cwd": cwd.display().to_string(),
        "hook_event_name": "PreToolUse",
        "tool_name": tool,
        "tool_input": args,
    })).unwrap()
}

fn bash(command: &str, cwd: &std::path::Path) -> HookInput {
    input("Bash", json!({ "command": command }), cwd)
}

fn denial(output: HookOutput) -> Option<String> {
    let value = serde_json::to_value(output).unwrap();
    (value
        .pointer("/hookSpecificOutput/permissionDecision")
        .and_then(Value::as_str)
        == Some("deny"))
    .then(|| {
        value
            .pointer("/hookSpecificOutput/permissionDecisionReason")
            .and_then(Value::as_str)
            .unwrap()
            .to_string()
    })
}

fn flagged(output: HookOutput) -> bool {
    assert!(!blocked(&output), "a demoted guard never blocks");
    warned(&output).contains(&"H-10")
}

fn assert_operator_credential_refusal(output: HookOutput, attempt: &str) {
    let reason = denial(output).unwrap_or_else(|| panic!("worker access was allowed: {attempt}"));
    assert!(reason.contains("[H-09]"), "{attempt}: {reason}");
}

fn role_env(role: &str) -> (TestEnvGuard, tempfile::TempDir) {
    let mut env = TestEnvGuard::temp_home();
    let config_home = tempfile::tempdir().unwrap();
    env.set("XDG_CONFIG_HOME", config_home.path());
    env.set("CAS_CLONE_PATH", config_home.path());
    env.set("CAS_AGENT_ROLE", role);
    env.set("CAS_AGENT_NAME", if role == "worker" { "quiet-wren-12" } else { "calm-owl-1" });
    env.set("CAS_FACTORY_SESSION", "cas-src-d757");
    (env, config_home)
}

const WRAPPED_CLIS: &[(&str, &str)] = &[
    ("vercel", "vercel env ls production"),
    ("vercel", "env VERCEL_ORG_ID=team_1 vercel env pull"),
    ("vercel", "sudo -u deploy vercel ls"),
    ("vercel", "sh -c 'vercel env ls production'"),
    ("vercel", "cd web && npx vercel logs"),
    ("vercel", "/usr/local/bin/vercel whoami"),
    ("neonctl", "neonctl projects list"),
    ("neonctl", "env NEON_PROJECT_ID=fixture neonctl branches list"),
    ("neonctl", "sh -c 'neonctl projects list'"),
    ("neonctl", "npx -y neonctl@latest projects list"),
    ("neonctl", "pnpm dlx neonctl projects list"),
    ("neonctl", "/usr/local/bin/neonctl projects list"),
];

/// Production database reach: a credential fetch, and a client aimed at a Neon endpoint without
/// the read-only login, however quoted or encoded. The login is the role in a URL, in the shape
/// Cassy makes (`cas_readonly_` and eight hex digits): another user, a look-alike role, a host
/// option or a bare host is not it.
const PRODUCTION_REACH: &[&str] = &[
    "neonctl connection-string main",
    "psql 'postgresql://app:fixture@ep-prod-1-pooler.us-east-2.aws.neon.tech/neondb' -c 'insert into t values (1)'",
    "pg_dump -h ep-prod-1.us-east-2.aws.neon\".\"tech -U app neondb",
    "pg_restore -d postgresql://app:fixture@ep-prod-1.us-east-2.aws.neon%2Etech/neondb dump.sql",
    "psql 'postgresql://app:fixture@203.0.113.7/neondb?options=endpoint%3Dep-prod-1' -c 'select 1'",
    "dropdb -h ep-prod-1.us-east-2.aws.neon.tech neondb",
    "PGHOST=ep-prod-1.us-east-2.aws.neon.tech psql -c 'delete from t'",
    "env PGHOST=ep-prod-1.us-east-2.aws.neon.tech psql -c 'delete from t'",
    "(export PGHOST=ep-prod-1.us-east-2.aws.neon.tech; psql -c 'delete from t')",
    "sh -c 'DATABASE_URL=postgresql://app:fixture@ep-prod-1.us-east-2.aws.neon.tech/neondb psql'",
    "psql 'postgresql://cas_readonly_0a1b2c3d:fixture@ep-prod-1.us-east-2.aws.neon.tech/neondb?user=app' -c 'select 1'",
    "psql 'postgresql://cas_readonly_0a1b2c3d:fixture@203.0.113.7/neondb?options=endpoint%3Dep-prod-1' -c 'select 1'",
    "psql -h ep-prod-1.us-east-2.aws.neon.tech -U cas_readonly_0a1b2c3d neondb",
    "psql 'host=ep-prod-1.us-east-2.aws.neon.tech user=cas_readonly_0a1b2c3d dbname=neondb'",
    "psql 'postgresql://cas_readonly:fixture@ep-prod-1.us-east-2.aws.neon.tech/neondb' -c 'select 1'",
    "psql 'postgresql://cas_readonly_admin:fixture@ep-prod-1.us-east-2.aws.neon.tech/neondb' -c 'select 1'",
];

/// Each command runs from the project; `{p}` names it. Refusals first, then
/// controls that must stay allowed.
fn assert_credential_cwd_cases(refused: &[&str], allowed: &[&str]) {
    let (_env, _config_home) = role_env("worker");
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let spell = |command: &str| command.replace("{p}", &format!("'{}'", project.path().display()));
    for command in refused.iter().map(|command| spell(command)) {
        assert_operator_credential_refusal(
            handle_pre_tool_use(&bash(&command, project.path()), Some(&cas_root)).unwrap(),
            &command,
        );
    }
    for command in allowed.iter().map(|command| spell(command)) {
        let output = handle_pre_tool_use(&bash(&command, project.path()), Some(&cas_root)).unwrap();
        assert!(denial(output).is_none(), "control was refused: {command}");
    }
}

#[test]
fn worker_function_body_cd_is_not_executed_cas_707a2() {
    assert_credential_cwd_cases(
        &[
            "cd ~; f() { cd {p}; }; cat .config/neonctl/credentials.json",
            "cd ~; function f { cd {p}; }; cat .config/neonctl/credentials.json",
            "f() { cat .config/neonctl/credentials.json; }; cd ~; f",
        ],
        &["f() { cat README.md; }; cd ~; f"],
    );
}

#[test]
fn worker_apply_patch_fixture_text_is_data_gh_2556() {
    let (_env, cwd) = role_env("worker");
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let patch = r#"*** Begin Patch
*** Add File: replay/driver.py
+import json
+CASE = {"tool_name": "Read", "tool_input": {"file_path": "~/.config/neonctl/credentials.json"}}
+print(json.dumps(CASE))
*** End Patch"#;
    let run = |command: &str| denial(handle_pre_tool_use(&bash(command, cwd.path()), Some(&cas_root)).unwrap());
    for command in [
        format!("apply_patch <<'PATCH'\n{patch}\nPATCH"),
        format!("cd '{}' && apply_patch <<'PATCH'\n{patch}\nPATCH", project.path().display()),
    ] {
        assert_eq!(run(&command), None, "{command}");
    }
    for command in [
        format!("apply_patch <<PATCH\n{patch}\nPATCH"),
        format!("cat <<'PATCH' > replay.txt\n{patch}\nPATCH"),
        format!("apply_patch <<'PATCH'\n{patch}\nPATCH\ncat ~/.config/neonctl/credentials.json"),
    ] {
        let reason = run(&command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("[H-09]"), "{command}: {reason}");
    }
}

#[test]
fn worker_piped_or_background_cd_keeps_credential_cwd_cas_707a2() {
    assert_credential_cwd_cases(
        &[
            "cd ~; cd {p} | :; cat .config/neonctl/credentials.json",
            "cd ~; cd {p} & cat .config/neonctl/credentials.json",
            "cd ~; true | cd {p} && cat .config/neonctl/credentials.json",
            "cd ~; { cd {p}; } & cat .config/neonctl/credentials.json",
        ],
        &["cd ~ && cat README.md | head -1"],
    );
}

#[test]
fn worker_readonly_ssh_project_db_and_checkout_glob_are_allowed_cas_ce2f() {
    let (_env, cwd) = role_env("worker");
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let command = r#"ssh own-peer python3 - <<'PY'
import glob, os, sqlite3
db = sqlite3.connect('file:'+os.path.expanduser('~/Petrastella/cassy/.cas/cas.db')+'?mode=ro', uri=True)
print(db.execute('SELECT id FROM artifacts LIMIT 1').fetchall())
print(db.execute('SELECT id FROM tasks LIMIT 1').fetchall())
print(glob.glob(os.path.expanduser('~/*/*/gabber')))
PY"#;
    let output = handle_pre_tool_use(&bash(command, cwd.path()), Some(&cas_root)).unwrap();
    let reason = denial(output);
    assert!(reason.is_none(), "{reason:?}");
}

#[test]
fn worker_skipped_branch_preserves_credential_cwd_cas_707a2() {
    let (_env, _config_home) = role_env("worker");
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let command = format!(
        "cd ~; if false; then cd '{}'; fi; cat .config/neonctl/credentials.json",
        project.path().display()
    );
    assert_operator_credential_refusal(
        handle_pre_tool_use(&bash(&command, project.path()), Some(&cas_root)).unwrap(),
        &command,
    );
    std::fs::create_dir(project.path().join("inner")).unwrap();
    for command in [
        "if false; then cd ~; fi; cat README.md".to_string(),
        "find ~ -name credentials.json -print".to_string(),
        format!("cd '{}' && printf safe; grep -R fixture-only ..", project.path().join("inner").display()),
        format!("cd '{}' && printf safe; for item in one; do printf safe; done; grep -R fixture-only ..", project.path().join("inner").display()),
    ] {
        assert!(
            denial(handle_pre_tool_use(&bash(&command, project.path()), Some(&cas_root)).unwrap())
                .is_none()
        );
    }
}

#[test]
fn worker_filename_discovery_under_home_is_not_a_credential_read_cas_47e1() {
    let (mut env, _config_home) = role_env("worker");
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("controlled HOME"));
    let store = home.join(".config/neonctl");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("credentials.json"), r#"{"token":"fixture-only"}"#).unwrap();
    // From a project dir, as a worker runs it; the fixture's config home is
    // itself a store parent.
    let project = tempfile::tempdir().unwrap();
    env.set("CAS_CLONE_PATH", project.path());
    let cwd = &project;
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    for listing in [
        "rg --files /Applications/Postgres.app /opt /usr/local ~/.local/share ~/Library/pnpm 2>/dev/null",
        "find ~ -path '*cas-worker/references/discipline.md' 2>/dev/null",
        "find node_modules -maxdepth 3 -type l -lname '*apps/*'",
        "find apps/frontend/node_modules apps/backend/node_modules -maxdepth 2 -type l -lname '/*'",
        "find apps/frontend/node_modules apps/backend/node_modules -maxdepth 2 -type l -name '/*'",
        "ls /opt; tail -5 install.log && rg --files ~/.local /opt -g initdb -g postgres -g pg_ctl",
        "rg --files /usr/lib/postgresql ~/.local 2>/dev/null | rg '/(initdb|pg_ctl|postgres)$'",
        "cat brief.md && printf '\\n--- SKILL PATHS ---\\n' && find ~ -path '*/cas-worker/SKILL.md' -print 2>/dev/null | head -20",
    ] {
        for redirect in ["", " > discovery.txt"] {
            let command = format!("{listing}{redirect}");
            let output = handle_pre_tool_use(&bash(&command, cwd.path()), Some(&cas_root)).unwrap();
            let reason = denial(output);
            assert!(reason.is_none(), "{command}: {reason:?}");
        }
    }
    // A listed name that reaches a reader is still a credential read.
    for command in [
        "find ~/.config/neonctl -type l -lname '/*'",
        "find ~ -name credentials.json -print0 | sort --files0-from=-",
        "find ~ -name credentials.json | (xargs cat)",
        // Another segment of the compound command reads a store.
        "cat ~/.config/neonctl/credentials.json && find ~ -name x | head -3",
        "find ~ -name credentials.json | head -3 ~/.config/neonctl/credentials.json",
        "find ~ -name credentials.json | xargs cat",
        "find ~ -name auth.json -exec cat {} +",
        "cat $(rg --files ~ | rg credentials.json)",
        "cat $(find ~ -name credentials.json)",
        "sort <(find ~ -name credentials.json)",
        "find ~ -name credentials.json > >(sort)",
        "find ~ -name credentials.json | while read -r f; do cat \"$f\"; done",
        // `--files` as an option value or after `--` is not the listing form.
        "rg -uuu -e --files -e . ~/.config",
        "rg -uuu --regexp=--files -e . ~/.config",
        "rg -uuu -- --files ~/.config",
        "cd ~/.config && rg fixture-only",
        // The same audit, for recursion and payload flags that were matched
        // by presence (each allowed by v4.20).
        "tar czf x.tgz --exclude --no-recursion ~/.config",
        "grep -d recurse token ~/.config",
        "cd ~/.config && zip -R x.zip '*.json'",
        "bash -oc pipefail 'cat ~/.config/neonctl/credentials.json'",
    ] {
        let output = handle_pre_tool_use(&bash(command, cwd.path()), Some(&cas_root)).unwrap();
        assert_operator_credential_refusal(output, command);
    }
}

/// The lists come from `factory.worker_denied_clis` and
/// `factory.worker_denied_mcp_tools`; an operator can change them.
#[test]
fn the_denied_lists_follow_project_config() {
    let (_env, home) = role_env("worker");
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let mut config = Config::load(&cas_root).unwrap_or_default();
    config.set("factory.worker_denied_clis", "netlify").unwrap();
    config.set("factory.worker_denied_mcp_tools", "mcp__neon__*").unwrap();
    config.save(&cas_root).unwrap();

    assert!(flagged(
        handle_pre_tool_use(&bash("netlify deploy --prod", home.path()), Some(&cas_root)).unwrap(),
    ));
    let vercel =
        handle_pre_tool_use(&bash("vercel ls", home.path()), Some(&cas_root)).unwrap();
    assert!(!flagged(vercel));
    let neon = handle_pre_tool_use(&bash("neonctl projects list", home.path()), Some(&cas_root)).unwrap();
    assert!(!flagged(neon));
    assert!(flagged(handle_pre_tool_use(
        &input("mcp__neon__run_sql", json!({}), home.path()), Some(&cas_root)
    ).unwrap()));
    config.set("factory.worker_denied_clis", "").unwrap();
    config.set("factory.worker_denied_mcp_tools", "").unwrap();
    config.save(&cas_root).unwrap();
    for (tool, args) in [
        ("Bash", json!({"command": "neonctl projects list"})),
        ("mcp__neon__list_projects", json!({})),
    ] {
        let output = handle_pre_tool_use(&input(tool, args, home.path()), Some(&cas_root)).unwrap();
        assert!(!flagged(output));
    }
}

#[test]
fn a_worker_reaches_production_only_through_the_read_only_login() {
    let (_env, clone) = role_env("worker");
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let env_file = worktree.path().join(".env.cas-db");
    let body = "DATABASE_URL='postgresql://app:fixture@ep-copy-2.us-east-2.aws.neon.tech/neondb'\nCAS_DB_BRANCH=cas-cas-1d65-1\nCAS_DB_BRANCH_ID=br-copy-2\n";
    std::fs::write(&env_file, body).unwrap();
    let now = chrono::Utc::now();
    let record = crate::db_branch::DbBranchRecord {
        task_id: "cas-1d65".into(),
        name: "cas-cas-1d65-1".into(),
        branch_id: "br-copy-2".into(),
        project_id: "demo".into(),
        parent_id: "br-dev".into(),
        parent_name: "dev".into(),
        worktree: worktree.path().to_path_buf(),
        env_file: env_file.clone(),
        created_at: now,
        expires_at: now + chrono::Duration::hours(1),
        state: crate::db_branch::DbBranchState::Live,
        deleted_at: None,
        last_attempt_at: None,
        last_error: None,
        env_sha256: Some(crate::db_branch::env_digest(body.as_bytes())),
    };
    crate::db_branch::save(&cas_root, "cas-1d65", &[record]).unwrap();
    let cwd = worktree.path().join("web");
    std::fs::create_dir_all(&cwd).unwrap();
    let refused = |command: &str, cwd: &std::path::Path| {
        denial(handle_pre_tool_use(&bash(command, cwd), Some(&cas_root)).unwrap())
            .is_some_and(|reason| crate::gates::codes_in(&reason).contains(&"H-17"))
    };
    for command in PRODUCTION_REACH {
        assert!(refused(command, cwd.as_path()), "{command}");
    }
    std::fs::create_dir(worktree.path().join(".git")).unwrap();
    for provisioned in [false, true] {
        if provisioned {
            std::fs::write(worktree.path().join(".env.cas-prod-ro"), "").unwrap();
        }
        let reason = denial(handle_pre_tool_use(&bash(PRODUCTION_REACH[0], &cwd), Some(&cas_root)).unwrap()).expect("refused");
        assert!(crate::gates::codes_in(&reason).contains(&"H-17"), "{reason}");
        assert_eq!(reason.contains(crate::db_branch::READONLY_ENV_FILE), provisioned, "{reason}");
    }
    let redirected = format!(
        "printf '%s\\n' 'DATABASE_URL=postgresql://app:fixture@ep-prod-1.us-east-2.aws.neon.tech/neondb' >> '{}'",
        clone.path().join("artifacts/neon.txt").display()
    );
    for command in [
        "psql 'postgresql://cas_readonly_0a1b2c3d:fixture@ep-prod-1-pooler.us-east-2.aws.neon.tech/neondb?sslmode=require&channel_binding=require' -c 'select count(*) from t'",
        "pg_dump --schema-only postgresql://cas_readonly_0a1b2c3d:fixture@ep-prod-1.us-east-2.aws.neon.tech/neondb",
        "CAS_PROD_RO_URL='postgresql://cas_readonly_0a1b2c3d:fixture@ep-prod-1.us-east-2.aws.neon.tech/neondb?sslmode=require' psql \"$CAS_PROD_RO_URL\" -Atc 'select 1'",
        ". ../.env.cas-prod-ro && psql \"$CAS_PROD_RO_URL\"",
        ". '/tmp/a worktree/.env.cas-prod-ro' && psql \"$CAS_PROD_RO_URL\" -f report.sql",
        "neonctl connection-string cas-cas-1d65-1 --pooled",
        "neonctl cs br-copy-2",
        "psql 'postgresql://app:fixture@ep-copy-2-pooler.us-east-2.aws.neon.tech/neondb' -c 'insert into t values (1)'",
        "set -a; . ../.env.cas-db; set +a; psql \"${DATABASE_URL}?sslmode=require\" -Atc 'select $1'",
        ". ../.env.cas-db && psql \"$DATABASE_URL\" -f migrations/001.sql",
        "psql postgresql://app:fixture@localhost/app -c 'delete from t'",
        "printf '%s\\n' 'postgresql://app:fixture@ep-prod-1.us-east-2.aws.neon.tech/neondb'",
        "cat <<'EOF'\n-- ep-prod-1.us-east-2.aws.neon.tech\nEOF",
        "echo DATABASE_URL=postgresql://app:fixture@ep-prod-1.us-east-2.aws.neon.tech/neondb",
        redirected.as_str(),
        "grep -r 'PGHOST=ep-prod-1' docs/",
    ] {
        let output = handle_pre_tool_use(&bash(command, &cwd), Some(&cas_root)).unwrap();
        assert!(denial(output).is_none(), "{command}");
    }
    // The ledger, not a worktree file, names the copy: a forged or edited env file is refused.
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(elsewhere.path().join(".env.cas-db"), body).unwrap();
    assert!(refused("neonctl cs br-copy-2", elsewhere.path()), "another worktree's copy is not this worker's");
    std::fs::write(&env_file, format!("{body}DATABASE_URL='postgresql://app:fixture@ep-prod-1.us-east-2.aws.neon.tech/neondb'\n")).unwrap();
    assert!(
        refused("psql 'postgresql://app:fixture@ep-copy-2.us-east-2.aws.neon.tech/neondb'", &cwd),
        "an edited env file no longer vouches for the copy's endpoint"
    );
}

/// A worker running a stock denied CLI through wrappers or a path is flagged,
/// with and without a CAS root.
#[test]
fn a_worker_is_flagged_for_default_clis_however_wrapped() {
    let (_env, home) = role_env("worker");
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    for (_, command) in WRAPPED_CLIS {
        for root in [Some(cas_root.as_path()), None] {
            assert!(flagged(handle_pre_tool_use(&bash(command, home.path()), root).unwrap()), "{command} was not flagged (root {root:?})");
        }
    }
    for command in ["git log --grep vercel", "cat vercel.json", "git log --grep neonctl", "cat .env.cas-db", "npm run build"] {
        let output = handle_pre_tool_use(&bash(command, home.path()), Some(&cas_root)).unwrap();
        assert!(!flagged(output));
    }
}

#[test]
fn worker_generated_artifact_preview_preserves_credential_guard_gh_2487() {
    let (mut env, config_home) = role_env("worker");
    let project = tempfile::tempdir().unwrap();
    env.set("CAS_CLONE_PATH", project.path());
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let [artifact_root, _] =
        crate::config::resolved_factory_artifact_paths(&cas_root, None).task_dirs("cas-4425");
    std::fs::create_dir_all(&artifact_root).unwrap();
    let run = |command: &str| handle_pre_tool_use(&bash(command, project.path()), Some(&cas_root)).unwrap();
    let init = format!("scratch=$(mktemp -d '{}/preview.XXXXXX')", artifact_root.display());
    let extracts = r#"git show HEAD:README.md > "$scratch/README.md" && git show HEAD:Cargo.toml > "$scratch/Cargo.toml""#;
    let preview = r#"(cd "$scratch" && bash -c 'head -n 1 ./README.md && wc -c ./Cargo.toml')"#;
    for assignment in [init.clone(), format!("scratch=$(mktemp -d -p '{}' preview.XXXXXX)", artifact_root.display())] {
        assert_eq!(denial(run(&format!("{assignment} && {extracts} && {preview}"))), None);
    }

    let outside = format!("scratch=$(mktemp -d '{}/preview.XXXXXX')", config_home.path().display());
    for command in [
        format!("{outside} && {extracts} && {preview}"),
        format!("{init}; {extracts} && {preview}"),
    ] {
        assert!(denial(run(&command)).is_some(), "{command}");
    }
    let protected_read = format!("{init} && {extracts} && (cd \"$scratch\" && cat ~/.config/neonctl/credentials.json)");
    assert_operator_credential_refusal(run(&protected_read), &protected_read);
}

#[test]
fn worker_argument_substitution_keeps_credential_reader_cas_707a2() {
    assert_credential_cwd_cases(
        &[
            "cat $(echo x) ~/.config/neonctl/credentials.json",
            "cd ~ && cat $(echo x) .config/neonctl/credentials.json",
            "cat $(echo x) $(echo y) ~/.config/neonctl/credentials.json",
            "head -n $(echo 5) ~/.local/share/com.vercel.cli/auth.json",
        ],
        &["cat $(echo x) README.md"],
    );
}

#[test]
fn worker_subshell_return_preserves_credential_cwd_cas_707a2() {
    let (_env, _config_home) = role_env("worker");
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let command = format!(
        "cd ~; (cd '{}'); cat .config/neonctl/credentials.json",
        project.path().display()
    );
    assert_operator_credential_refusal(
        handle_pre_tool_use(&bash(&command, project.path()), Some(&cas_root)).unwrap(),
        &command,
    );
    for command in [
        "printf safe; (cd ~); cat .config/neonctl/credentials.json".to_string(),
        format!(
            "cd ~ && pushd '{}' && cat .config/neonctl/credentials.json; popd",
            project.path().display()
        ),
    ] {
        assert!(
            denial(handle_pre_tool_use(&bash(&command, project.path()), Some(&cas_root)).unwrap())
                .is_none()
        );
    }
}

/// A worker's neonctl write is the production-database rail (H-17): refused even after an earlier
/// flagged CLI, through a package runner, with the CLI list emptied, and as Neon SQL dispatched
/// through mcp_execute.
#[test]
fn a_worker_neonctl_write_is_refused_as_the_production_rail() {
    let (_env, home) = role_env("worker");
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let skill = project.path().join(".claude/skills/neon-database");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "<!-- keep neon-ids -->\n| **org_id** | `org-1` |\n| **projectId** | `demo` |\n| **databaseName** | `neondb` |\n| **production branchId** | `br-recorded-production` |\n| **staging branchId** | `br-demo` |\n<!-- /keep neon-ids -->\n").unwrap();
    let refused = |input: HookInput, root: Option<&std::path::Path>| {
        let reason = denial(handle_pre_tool_use(&input, root).unwrap()).expect("refused");
        crate::gates::codes_in(&reason)
    };
    for command in [
        "neonctl branches reset production",
        "neonctl branches reset br-recorded-production",
        "neonctl branches reset br-unrecorded",
        "neonctl branches reset \"$UNRESOLVED_BRANCH\"",
        "neonctl branches reset --project-id demo production",
        "neonctl --project-id=demo branches reset br-recorded-production",
        "neonctl branches reset --project-id demo br-unrecorded",
        "neonctl branches reset --project-id other br-demo",
        "neonctl branches reset --branch main br-demo",
        "vercel ls; neonctl projects delete demo",
        "npx -y neonctl@latest projects delete demo",
        "sh -c 'neonctl databases delete --name app'",
        "neonctl --project-id demo connection-string main",
        "sh -c 'neonctl connection-string main'",
        "neonctl cs br-recorded-production --pooled",
        "neonctl connection-string",
        "neonctl roles get-password --role-name app --branch main",
    ] {
        assert!(refused(bash(command, home.path()), Some(&cas_root)).contains(&"H-17"), "{command}");
    }
    for command in [
        "neonctl branches delete br-demo",
        "neonctl --project-id demo branches reset --branch-id br-demo",
        "neonctl branches reset --project-id demo br-demo",
        "neonctl databases delete --name app --branch br-demo",
        "neonctl --project-id demo branches list",
        "neonctl branches --project-id demo list",
        "neonctl branches list --project-id=demo --output json",
        "neonctl branches schema-diff main br-qa",
        "neonctl --project-id demo branches schema-diff main br-qa",
        "npx -y neonctl@latest --project-id demo branches list",
    ] {
        assert!(flagged(handle_pre_tool_use(&bash(command, home.path()), Some(&cas_root)).unwrap()), "{command}: only a production mutation is the rail");
    }
    let mut config = Config::load(&cas_root).unwrap_or_default();
    config.set("factory.worker_denied_clis", "").unwrap();
    config.save(&cas_root).unwrap();
    for (command, root) in [
        ("neonctl branches reset production", Some(cas_root.as_path())),
        ("neonctl branches reset br-unrecorded", Some(cas_root.as_path())),
        ("neonctl branches reset br-demo", None),
    ] {
        assert!(refused(bash(command, home.path()), root).contains(&"H-17"), "{command}");
    }
    assert!(denial(handle_pre_tool_use(&bash("neonctl branches delete br-demo", home.path()), Some(&cas_root)).unwrap()).is_none());
    let output = handle_pre_tool_use(&bash("neonctl projects list", home.path()), Some(&cas_root)).unwrap();
    assert!(denial(output).is_none(), "a neonctl read is not the rail");
    let read_call = input("mcp__cas__mcp_execute", json!({"code": {
        "server": "neon", "tool": "run_sql", "args": {"sql": "SELECT 1"},
        "arguments": {"sql": "SELECT 2"}
    }}), home.path());
    assert!(denial(handle_pre_tool_use(&read_call, Some(&cas_root)).unwrap()).is_none());
    for code in [
        json!({"server": "neon", "tool": "run_sql", "arguments": {"sql": "DELETE FROM users"}}),
        json!({"server": "neon", "tool": "run_sql", "arguments": {"sql": "SELECT 1"}, "args": {"sql": "DELETE FROM users"}}),
        json!({"server": "neon", "tool": "run_sql", "args": {"sql": "SELECT 1"}, "arguments": {"sql": "DELETE FROM users"}}),
        json!([{"server": "neon", "tool": "run_sql_transaction", "arguments": {"sqlStatements": ["SELECT 1"]}, "args": {"sqlStatements": ["SELECT 1", "DELETE FROM users"]}}]),
        json!(json!({"server": "neon", "tool": "run_sql", "arguments": {"sql": "SELECT 1"}, "args": {"sql": "DELETE FROM users"}}).to_string()),
        json!("neon.run_sql({\"sql\": \"UPDATE users SET admin = true\"})"),
    ] {
        let call = input("mcp__cas__mcp_execute", json!({ "code": code }), home.path());
        assert!(refused(call, Some(&cas_root)).contains(&"H-17"), "{code}");
    }
    let read = input("mcp__cas__mcp_execute", json!({"code": {"server": "neon", "tool": "run_sql", "arguments": {"sql": "SELECT 1"}}}), home.path());
    assert!(denial(handle_pre_tool_use(&read, Some(&cas_root)).unwrap()).is_none());
}

#[test]
fn worker_backgrounded_local_journey_launcher_is_allowed_gh_2458() {
    let (_env, config_home) = role_env("worker");
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let run = |command: &str| handle_pre_tool_use(&bash(command, project.path()), Some(&cas_root)).unwrap();
    let artifacts = config_home.path().join("artifacts");
    let launcher = r#"artifacts=ARTIFACTS; nohup bash -c 'JOURNEY_OUTPUT="$1/return-playwright" JOURNEY_RECEIPTS="$1/return-journeys" npm --prefix hub-web run journeys -- e2e/journeys/supervisor-commands.journey.ts --grep HUB-J27 --workers=1; status=$?; printf "HUB-J27 exit: %s\n" "$status"; exit "$status"' bash "$artifacts" > "$artifacts/return-reload-journey.log" 2>&1 < /dev/null & printf 'HUB-J27 PID=%s\n' "$!""#
        .replace("ARTIFACTS", &artifacts.display().to_string());
    assert_eq!(denial(run(&launcher)), None, "{launcher}");
    // The same launcher shape that hands the payload a store is still refused.
    let reading = format!(
        "artifacts={}; nohup bash -c 'cat \"$2/credentials.json\"' bash \"$artifacts\" ~/.config/neonctl > \"$artifacts/read.log\" 2>&1 < /dev/null &",
        artifacts.display(),
    );
    assert_operator_credential_refusal(run(&reading), &reading);
}

#[test]
fn worker_unresolved_credential_cwd_is_refused_cas_707a2() {
    assert_credential_cwd_cases(
        &[
            "cd ~; (cd {p}; cd \"$UNSET_DIR\"; :); cat .config/neonctl/credentials.json",
            "cd ~; if false; then cd {p}; cd \"$UNSET_DIR\"; fi; cat .config/neonctl/credentials.json",
            "cd \"$UNSET_DIR\"; cat .config/neonctl/credentials.json",
            "cd {p}; { cd ~; cd {p}; } | cat; cd ~; for f in a; do echo $f | cat; done; cat .config/neonctl/credentials.json",
            "cd {p}; { cd ~; :; } && for f in a; do echo $f | cat; done; cat .config/neonctl/credentials.json",
            "for d in {p} ~; do cd $d; cat .config/neonctl/credentials.json; done",
            "cd ~; cd {p}; if false; then cd ..; fi; cd -; cat .config/neonctl/credentials.json",
            "cd ~; true || { :; cd {p}; }; cat .config/neonctl/credentials.json",
            "cd ~; for x in a; do D={p}; done; cd \"$D\"; cat .config/neonctl/credentials.json",
            "cd ~; for x in; do \"done\"; D={p}; done; cd \"$D\"; cat .config/neonctl/credentials.json",
            "cd ~; cd {p}; cd \"$OLDPWD\" && cat .config/neonctl/credentials.json",
            // A payload's positional parameters and quoted substitutions run.
            "bash -c 'cat \"$1/credentials.json\"' bash ~/.config/neonctl",
            // A child shell does not receive a non-exported variable.
            "A={p}; bash -c 'cd \"$A$HOME/.config/neonctl\" && cat credentials.json'",
            "echo \"$(cat ~/.config/neonctl/credentials.json)\"",
        ],
        &[
            "cd \"$UNSET_DIR\" && git status",
            "cd ~; cd {p}; cd ~; for f in a; do grep x $f | head; done; cd - >/dev/null; rg -n needle .",
            "cd {p}; cd ~; cd \"$OLDPWD\" && rg -n needle .",
            "A={p}; bash -c 'cat \"$1/README.md\"' bash \"$A\"",
            "cd ~/.cas/*/x && grep -rn needle .",
            "cd ~; cd {p}; cd - >/dev/null; cd {p}; cat .config/neonctl/credentials.json",
            "D={p}; cd \"$D\" && cat .config/neonctl/credentials.json; for x in a; do :; done",
            "for x in a; do :; done; D={p}; cd \"$D\" && cat .config/neonctl/credentials.json",
        ],
    );
}

#[test]
fn supervisor_and_plain_session_may_read_operator_auth_stores_cas_5120() {
    for role in ["supervisor", ""] {
        let (mut env, cwd) = role_env(role);
        if role.is_empty() {
            env.remove("CAS_AGENT_ROLE");
            env.remove("CAS_FACTORY_SESSION");
        }
        let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("controlled HOME"));
        let project = tempfile::tempdir().unwrap();
        let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
        for (tool, args) in [
            ("Read", json!({"file_path": home.join(".config/neonctl/credentials.json").display().to_string()})),
            ("Read", json!({"file_path": home.join(".local/share/com.vercel.cli/auth.json").display().to_string()})),
            ("Bash", json!({"command": format!("cat '{}'", home.join(".config/neonctl/credentials.json").display())})),
            ("Bash", json!({"command": format!("head -n 1 '{}'", home.join(".local/share/com.vercel.cli/auth.json").display())})),
            ("Grep", json!({"path": "~/.config/neonctl", "pattern": "token"})),
            ("Grep", json!({"path": "~/.local/share/com.vercel.cli", "pattern": "token"})),
        ] {
            let output = handle_pre_tool_use(&input(tool, args, cwd.path()), Some(&cas_root)).unwrap();
            let reason = denial(output);
            assert!(reason.is_none(), "{role:?} {tool} credential access was refused: {reason:?}");
        }
        for path in ["credentials.json", "id_rsa"] {
            let output = handle_pre_tool_use(
                &input("Read", json!({
                    "file_path": project.path().join(path),
                    "path": home.join(".local/share/com.vercel.cli/auth.json"),
                }), cwd.path()),
                Some(&cas_root),
            )
            .unwrap();
            let reason = denial(output).expect("unrelated credentials must stay protected");
        }
    }
}

#[test]
fn worker_dependency_logging_after_a_literal_cd_is_allowed_gh_2171() {
    let (_env, config_home) = role_env("worker");
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let run = |command: &str| handle_pre_tool_use(&bash(command, project.path()), Some(&cas_root)).unwrap();
    let logging = "pnpm audit --prod --json > \"$A/audit-prod.json\" 2> \"$A/audit-prod.err\"; \
         pnpm audit --json > \"$A/audit.json\" 2>&1; \
         nohup pnpm install --frozen-lockfile > \"$A/install.log\" 2>&1 &";
    let (project_dir, artifacts) = (project.path().display(), config_home.path().join("artifacts"));
    let audit = format!("A='{}'; cd '{project_dir}'; {logging}", artifacts.display());
    assert_eq!(denial(run(&audit)), None, "{audit}");
    let after_cd = format!("cd '{project_dir}'; A='{}'; {logging}", artifacts.display());
    assert_eq!(denial(run(&after_cd)), None, "{after_cd}");
    let unbound = format!("A='{}'; export PATH=\"/opt/node@26/bin:$PATH\"; cd '{project_dir}'; {logging}", artifacts.display());
    assert!(denial(run(&unbound)).is_some(), "{unbound}");
    for read in [
        "cd \"$WORKSPACE_DIR\"; S=~/.config/neonctl; cat \"$S/credentials.json\"",
        "cd ~; S=.config/neonctl; cat \"$S/credentials.json\"",
        "F=\"$HOME/.config/neonctl/credentials.json\"; cat \"$F\"",
        // A later, command-local or piped rebinding cannot clear the refusal.
        "F=credentials.json; cat \"$HOME/.config/neonctl/$F\"; F=../../../harmless",
        "F=credentials.json; F=../../../harmless true; cat \"$HOME/.config/neonctl/$F\"",
        "F=.config/neonctl/credentials.json; F=README.md true; cat \"$HOME/$F\"",
        "F=credentials.json; true | F=../../../harmless; cat \"$HOME/.config/neonctl/$F\"",
        "printf '%s\\n' F=../../../harmless; cat \"$HOME/.config/neonctl/$F\"",
    ] {
        assert_operator_credential_refusal(run(read), read);
    }
}

#[test]
fn guide_shell_guard_stops_interactive_auth_without_echoing_input() {
    let (mut env, home) = role_env("supervisor");
    env.set("CAS_HOOK_HARNESS", "codex");
    env.remove("OP_SERVICE_ACCOUNT_TOKEN");
    env.remove("OP_CONNECT_HOST");
    env.remove("OP_CONNECT_TOKEN");

    // Native Codex projects exec_command.cmd as Bash.command.
    let check = |call: HookInput, blocked: bool| {
        let output = crate::hooks::handle_hook_with_root("PreToolUse", call.clone(), || None::<&std::path::Path>).unwrap();
        let wire = serde_json::to_string(&output).unwrap();
        assert!(!wire.contains("SENTINEL") && !wire.contains("OP_SERVICE_ACCOUNT_TOKEN"), "{wire}");
        assert_eq!(wire.matches("cas guide preview").count(), usize::from(blocked), "{:?}: {wire}", call.tool_input);
        assert_eq!(denial(output).is_some(), blocked, "{:?}: {wire}", call.tool_input);
    };
    let shell = |command, blocked| check(bash(command, home.path()), blocked);
    for command in [
        "op", "op signin; op vault list", "op whoami", "op run -- app --help",
        "OP_SERVICE_ACCOUNT_TOKEN=SENTINEL command /usr/bin/op item get SENTINEL",
        "true && env FOO=bar timeout 5 bash -lc '/opt/bin/hitchhiker secrets vaults check demo --json'",
        "printf '%s' \"$(op read op://SENTINEL/item/key)\"",
        "env -S 'op account list'", "sh <<'SH'\nop vault list\nSH",
        "bash -c -- 'op vault list'", "sh -ec -- 'op whoami'",
        "bash <<< 'op vault list'", "<<<'op vault list' env bash -s", "bash -n +n /dev/stdin <<< 'op whoami'",
        "env bash <<'SH'\nop vault list\nSH", "printf '%s' 'op vault list' | sh",
        "timeout -- 5 op vault list", "flock -- lock op vault list", "chrt -- 1 op vault list",
        "env -S 'hitchhiker project plan' --check-vaults",
        "timeout 1s env --split-string='bash -lc' 'op read op://SENTINEL/item/key'",
        "env -vS'hitchhiker project plan' --check-vaults",
        "env -S 'TAG=x;y op vault list'", "env -S 'TAG=x|y hitchhiker project plan' --check-vaults",
        "bash -c 'sh' <<'EOF'\nop vault list\nEOF", "bash -lc 'exec bash -s' <<< 'op whoami'",
        "printf 'op %s\\n' 'vault list' | sh", "printf '%s %s\\n' op whoami | bash -c sh",
        "cat <<'EOF' | bash -c sh\nop vault list\nEOF", "printf '%b' 'op whoami' | bash",
        "hitchhiker doctor", "hitchhiker setup demo", "hitchhiker secrets seed demo --yes",
        "hitchhiker setup help", "hitchhiker secrets vaults check help",
        "hitchhiker --non-interactive secrets add demo --yes",
        "hitchhiker --registry help --json secrets vaults check demo",
        "hitchhiker --non-interactive --hub /demo project plan --input-json - --check-vaults",
    ] {
        shell(command, true);
    }
    for (tool, args) in [
        ("exec_command", json!({"cmd":"op vault list"})),
        ("run_command", json!({"CommandLine":"op vault list"})),
        ("run_terminal_command", json!({"command":"op vault list"})),
        ("shell", json!({"command":"op vault list"})),
    ] {
        check(input(tool, args, home.path()), true);
    }
    for command in [
        "cas guide preview", "hitchhiker setup demo --dry-run", "hitchhiker secrets seed demo --dry-run",
        "hitchhiker secrets vaults check --help", "hitchhiker sync status --json", "hitchhiker validate",
        "hitchhiker secrets help seed", "hitchhiker secrets vaults help check",
        "hitchhiker project plan --input-json -", "hitchhiker project plan --check-vaults --help",
        "hitchhiker --registry=demo project apply --input-json - --create-only --save-infra --sync-push",
        "op --version", "op item get -h", "command -v op", "git status",
        "printf '%s' 'op vault list; hitchhiker doctor'", "cat <<'EOF'\nop read op://demo/item/key\nEOF",
        "cat <<< 'op vault list'", "bash -c cat <<< 'op vault list'",
        "bash -c -- 'echo ok' 'op vault list'", "env -S 'printf %s' 'ok; op vault list'",
        "env -S 'hitchhiker project plan' --input-json -",
        "env -S 'echo x;op vault list'", "printf 'echo %s\\n' 'op vault list' | sh",
        "bash -n /dev/stdin <<< 'op whoami'", "bash -nc 'op vault list'", "bash -o noexec -c 'op whoami'",
        "bash -c 'sh -n' <<'EOF'\nop vault list\nEOF", "printf '%s' 'op whoami' | bash -n",
    ] {
        shell(command, false);
    }
    env.set("OP_SERVICE_ACCOUNT_TOKEN", "  ");
    shell("op vault list", true);
    env.set("OP_SERVICE_ACCOUNT_TOKEN", "SENTINEL");
    shell("op vault list", false);
    shell("hitchhiker secrets vaults check demo", false);
    shell("hitchhiker project plan --check-vaults", false);
    shell("env -vS'hitchhiker project plan' --check-vaults", false);
    shell("env -u sudo op whoami", false);
    shell("env -i true; op whoami", false);
    shell("op whoami; unset OP_SERVICE_ACCOUNT_TOKEN", false);
    shell("op --account demo signin", true);
    for command in [
        "env -i op vault list", "unset OP_SERVICE_ACCOUNT_TOKEN; op vault list",
        "env -iv op vault list", "env -vi op vault list", "exec -cl op vault list",
        "env -vu OP_SERVICE_ACCOUNT_TOKEN op vault list", "env -S '-i op vault list'",
        "env -u exec -i op vault list", "env -S '-u exec -i op whoami'",
        "exec -a env -c op whoami", "env -i bash -c sh <<< 'op vault list'",
        "env -u OP_SERVICE_ACCOUNT_TOKEN sh -c 'hitchhiker doctor'",
        "OP_SERVICE_ACCOUNT_TOKEN=SENTINEL op vault list",
    ] {
        shell(command, true);
    }
    env.remove("OP_SERVICE_ACCOUNT_TOKEN");
    env.set("OP_CONNECT_TOKEN", "SENTINEL");
    shell("op item get demo", true);
    env.set("OP_CONNECT_HOST", "https://fixture.invalid");
    shell("op item get demo", false);
    shell("op signin", true);
    shell("hitchhiker secrets vaults check demo", true);
}
