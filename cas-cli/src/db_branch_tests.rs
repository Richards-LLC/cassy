use super::*;
use std::sync::Mutex;

/// A stubbed Neon: a branch list, and a log of every mutation.
#[derive(Default)]
struct StubNeon {
    branches: Mutex<Vec<NeonBranchInfo>>,
    created: Mutex<Vec<(String, String)>>,
    deleted: Mutex<Vec<String>>,
    connection: Option<String>,
    fail_connection: bool,
    fail_delete: bool,
    /// Every script `run_sql` was handed, with the connection it ran on.
    sql: Mutex<Vec<(String, String)>>,
    /// When set, the owner connection comes from this (fake) neonctl.
    via_neonctl: Option<NeonCli>,
}

const CONNECTION: &str = "postgresql://owner:s3cret@ep-x.neon.tech/neondb?sslmode=require";

impl StubNeon {
    fn with(branches: &[(&str, &str, bool)]) -> Self {
        Self {
            branches: Mutex::new(
                branches
                    .iter()
                    .map(|(id, name, is_default)| NeonBranchInfo {
                        id: id.to_string(),
                        name: name.to_string(),
                        is_default: *is_default,
                    })
                    .collect(),
            ),
            ..Self::default()
        }
    }
}

impl NeonBranchApi for StubNeon {
    async fn list_branches(&self, _project_id: &str) -> Result<Vec<NeonBranchInfo>, String> {
        Ok(self.branches.lock().unwrap().clone())
    }
    async fn create_branch(
        &self,
        _project_id: &str,
        name: &str,
        parent_id: &str,
    ) -> Result<NeonBranchInfo, String> {
        let branch = NeonBranchInfo {
            id: format!("br-new-{}", self.created.lock().unwrap().len() + 1),
            name: name.to_string(),
            is_default: false,
        };
        self.created
            .lock()
            .unwrap()
            .push((name.to_string(), parent_id.to_string()));
        self.branches.lock().unwrap().push(branch.clone());
        Ok(branch)
    }
    async fn connection_string(
        &self,
        project_id: &str,
        branch_id: &str,
    ) -> Result<String, String> {
        if let Some(cli) = &self.via_neonctl {
            return cli.connection_string(project_id, branch_id).await;
        }
        if self.fail_connection {
            Err(format!("upstream said no for {CONNECTION}"))
        } else {
            Ok(self.connection.clone().unwrap_or_else(|| CONNECTION.to_string()))
        }
    }
    async fn run_sql(&self, connection: &str, sql: &str) -> Result<(), String> {
        self.sql.lock().unwrap().push((connection.to_string(), sql.to_string()));
        Ok(())
    }
    async fn delete_branch(&self, _project_id: &str, branch_id: &str) -> Result<(), String> {
        if self.fail_delete {
            return Err("neon is down".to_string());
        }
        self.deleted.lock().unwrap().push(branch_id.to_string());
        self.branches
            .lock()
            .unwrap()
            .retain(|branch| branch.id != branch_id);
        Ok(())
    }
}

fn binding() -> NeonProjectBinding {
    NeonProjectBinding {
        project_id: "proj-1".to_string(),
        labels: vec![
            ("production".to_string(), "br-prod".to_string()),
            ("staging".to_string(), "br-staging".to_string()),
            ("dev".to_string(), "br-dev".to_string()),
        ],
        source: PathBuf::from(".claude/skills/neon-database/SKILL.md"),
    }
}

fn neon() -> StubNeon {
    StubNeon::with(&[
        ("br-prod", "main", true),
        ("br-staging", "staging", false),
        ("br-dev", "dev", false),
    ])
}

/// A cas root and a real git worktree for the env file.
fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let cas_root = tmp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let worktree = tmp.path().join("worktree");
    std::fs::create_dir_all(&worktree).unwrap();
    let status = crate::bounded_process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&worktree)
        .status()
        .unwrap();
    assert!(status.success());
    (tmp, cas_root, worktree)
}

#[test]
fn names_belong_only_to_their_task() {
    assert_eq!(branch_name("cas-0033", 1), "cas-cas-0033-1");
    assert!(owns_branch_name("cas-0033", "cas-cas-0033-12"));
    assert!(!owns_branch_name("cas-0033", "cas-cas-0033-"));
    assert!(!owns_branch_name("cas-0033", "cas-cas-0033-1x"));
    assert!(!owns_branch_name("cas-0033", "cas-cas-00331-1"));
    assert!(!owns_branch_name("cas-0033", "main"));
    assert_eq!(
        next_index(
            "cas-0033",
            ["cas-cas-0033-1", "cas-cas-0033-4", "cas-cas-9-7"]
        ),
        5
    );
    assert_eq!(next_index("cas-0033", ["dev"]), 1);
}

#[test]
fn parses_branches_and_connection_strings_from_tool_text() {
    let listed = r#"Here are the branches: {"branches":[{"id":"br-prod","name":"main","default":true},{"id":"br-dev","name":"dev","primary":false}]}"#;
    let branches = parse_branches(listed);
    assert_eq!(branches.len(), 2);
    assert!(branches[0].is_default);
    assert!(!branches[1].is_default);
    // An MCP envelope nests the payload as a JSON string.
    let enveloped = serde_json::json!({"content":[{"type":"text","text":"{\"branch\":{\"id\":\"br-new\",\"name\":\"cas-cas-1-1\"}}"}]}).to_string();
    assert_eq!(parse_branches(&enveloped)[0].id, "br-new");

    let text = format!("Connection string: \"{CONNECTION}\" (keep it secret)");
    assert_eq!(
        extract_connection_string(&text).as_deref(),
        Some(CONNECTION)
    );
    let redacted = redact_connection_strings(&text);
    assert!(!redacted.contains("s3cret"), "{redacted}");
    assert!(
        redacted.contains("<connection string redacted>"),
        "{redacted}"
    );
}

#[test]
fn a_production_parent_is_refused() {
    let branches = neon().branches.into_inner().unwrap();
    for requested in ["production", "br-prod", "main"] {
        let error = resolve_parent(&binding(), Some(requested), &branches).unwrap_err();
    }
    // Neon's default branch is production even when nothing labels it.
    let unlabelled = NeonProjectBinding {
        labels: vec![],
        ..binding()
    };
    let error = resolve_parent(&unlabelled, Some("br-prod"), &branches).unwrap_err();

    // No request: dev first, then staging; never production.
    assert_eq!(
        resolve_parent(&binding(), None, &branches).unwrap().id,
        "br-dev"
    );
    let staging_only = NeonProjectBinding {
        labels: vec![
            ("production".to_string(), "br-prod".to_string()),
            ("staging".to_string(), "br-staging".to_string()),
        ],
        ..binding()
    };
    assert_eq!(
        resolve_parent(&staging_only, None, &branches).unwrap().id,
        "br-staging"
    );
    let prod_only = NeonProjectBinding {
        labels: vec![("production".to_string(), "br-prod".to_string())],
        ..binding()
    };
    assert!(
        resolve_parent(&prod_only, None, &branches)
            .unwrap_err()
            .contains("no dev or staging")
    );
    assert!(
        resolve_parent(&binding(), Some("br-missing"), &branches)
            .unwrap_err()
            .contains("not found")
    );
}

#[test]
fn project_binding_reads_the_generated_skill_file() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(
        project_binding(tmp.path())
            .unwrap_err()
            .contains("cas integrate neon init")
    );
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

#[tokio::test]
async fn provision_writes_a_private_git_excluded_env_file_and_records_the_branch() {
    let (_tmp, cas_root, worktree) = setup();
    const SHELL_CONNECTION: &str = "postgresql://owner:s3cret'raw$raw@ep-x.neon.tech/neondb?sslmode=require&channel_binding=require";
    let api = StubNeon { connection: Some(SHELL_CONNECTION.into()), ..neon() };
    let now = Utc::now();
    let record = provision(
        &api,
        &cas_root,
        &binding(),
        "cas-0033",
        &worktree,
        None,
        now,
    )
    .await
    .unwrap();
    assert_eq!(record.name, "cas-cas-0033-1");
    assert_eq!(record.parent_id, "br-dev");
    assert_eq!(record.state, DbBranchState::Live);
    assert_eq!(record.expires_at, now + Duration::hours(TTL_HOURS));
    assert_eq!(
        api.created.lock().unwrap()[0],
        ("cas-cas-0033-1".to_string(), "br-dev".to_string())
    );

    let env = worktree.join(ENV_FILE);
    assert_eq!(record.env_file, env);
    assert!(record.verified_env().is_some(), "the ledger trusts the env file it wrote");
    let body = std::fs::read_to_string(&env).unwrap();
    // Both dotenv consumers and a sourced shell must use the disposable
    // branch, including projects whose datasource reads DIRECT_URL.
    let values = dotenvy::from_read_iter(body.as_bytes())
        .collect::<Result<std::collections::BTreeMap<_, _>, _>>().unwrap();
    assert_eq!(values.get("DATABASE_URL").map(String::as_str), Some(SHELL_CONNECTION));
    assert_eq!(values.get("DIRECT_URL").map(String::as_str), Some(SHELL_CONNECTION));
    let sourced = crate::bounded_process::Command::new("sh")
        .args(["-c", ". \"$1\"; test \"$DATABASE_URL\" = \"$2\" && test \"$DIRECT_URL\" = \"$2\"", "sh"])
        .arg(&env).arg(SHELL_CONNECTION).status().unwrap();
    assert!(sourced.success());
    assert!(
        body.contains(&format!("CAS_DB_BRANCH_ID={}\n", record.branch_id)),
        "{body}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&env).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let ignored = crate::bounded_process::Command::new("git")
        .args(["check-ignore", "-q", ENV_FILE])
        .current_dir(&worktree)
        .status()
        .unwrap();
    assert!(ignored.success(), "{ENV_FILE} must be git-ignored");

    // The ledger holds the record, and never the connection string.
    assert_eq!(load(&cas_root, "cas-0033"), vec![record.clone()]);
    let ledger = std::fs::read_to_string(ledger_path(&cas_root, "cas-0033").unwrap()).unwrap();
    assert!(!ledger.contains("s3cret"), "{ledger}");
    assert!(!render_record(&record).contains("s3cret"));

    // The next one gets the next index, and the cap holds.
    let second = provision(
        &api,
        &cas_root,
        &binding(),
        "cas-0033",
        &worktree,
        Some("staging"),
        now,
    )
    .await
    .unwrap();
    assert_eq!(second.name, "cas-cas-0033-2");
    assert_eq!(second.parent_id, "br-staging");
    provision(
        &api,
        &cas_root,
        &binding(),
        "cas-0033",
        &worktree,
        None,
        now,
    )
    .await
    .unwrap();
    let capped = provision(
        &api,
        &cas_root,
        &binding(),
        "cas-0033",
        &worktree,
        None,
        now,
    )
    .await
    .unwrap_err();
    assert!(capped.contains("cap"), "{capped}");
}

#[tokio::test]
async fn provision_refuses_production_and_creates_nothing() {
    let (_tmp, cas_root, worktree) = setup();
    let api = neon();
    let error = provision(
        &api,
        &cas_root,
        &binding(),
        "cas-0033",
        &worktree,
        Some("main"),
        Utc::now(),
    )
    .await
    .unwrap_err();

    assert!(api.created.lock().unwrap().is_empty());
    assert!(!worktree.join(ENV_FILE).exists());
    assert!(load(&cas_root, "cas-0033").is_empty());
}

#[tokio::test]
async fn a_failed_env_write_deletes_the_new_branch_and_redacts_the_error() {
    let (_tmp, cas_root, worktree) = setup();
    let api = StubNeon {
        fail_connection: true,
        ..neon()
    };
    let error = provision(
        &api,
        &cas_root,
        &binding(),
        "cas-0033",
        &worktree,
        None,
        Utc::now(),
    )
    .await
    .unwrap_err();
    assert!(!error.contains("s3cret"), "{error}");

    assert_eq!(api.deleted.lock().unwrap().as_slice(), ["br-new-1"]);
    assert!(load(&cas_root, "cas-0033").is_empty());
}

#[tokio::test]
async fn teardown_deletes_only_the_tasks_own_branches_and_removes_the_env_file() {
    let (_tmp, cas_root, worktree) = setup();
    let api = neon();
    let now = Utc::now();
    let mine = provision(
        &api,
        &cas_root,
        &binding(),
        "cas-0033",
        &worktree,
        None,
        now,
    )
    .await
    .unwrap();
    // A record that does not carry this task's name prefix is never deleted.
    let mut records = load(&cas_root, "cas-0033");
    let mut foreign = mine.clone();
    foreign.name = "dev".to_string();
    foreign.branch_id = "br-dev".to_string();
    records.push(foreign);
    save(&cas_root, "cas-0033", &records).unwrap();

    let report = teardown(&api, &cas_root, "cas-0033", |_| true, now)
        .await
        .unwrap();
    assert_eq!(report.deleted.len(), 1);
    assert_eq!(
        api.deleted.lock().unwrap().as_slice(),
        [mine.branch_id.as_str()]
    );
    assert!(!worktree.join(ENV_FILE).exists());
    let after = load(&cas_root, "cas-0033");
    assert_eq!(after[0].state, DbBranchState::Deleted);
    assert_eq!(
        after[1].state,
        DbBranchState::Live,
        "the foreign record is untouched"
    );
    // Nothing is left to delete for this task.
    let again = teardown(
        &api,
        &cas_root,
        "cas-0033",
        |record| record.name != "dev",
        now,
    )
    .await
    .unwrap();
    assert!(again.deleted.is_empty() && again.failed.is_empty());
}

#[tokio::test]
async fn a_failed_deletion_stays_pending_and_is_retried_after_a_rest() {
    let (_tmp, cas_root, worktree) = setup();
    let now = Utc::now();
    provision(
        &neon(),
        &cas_root,
        &binding(),
        "cas-0033",
        &worktree,
        None,
        now,
    )
    .await
    .unwrap();
    let down = StubNeon {
        fail_delete: true,
        ..neon()
    };
    let report = teardown(&down, &cas_root, "cas-0033", |_| true, now)
        .await
        .unwrap();
    assert_eq!(report.failed.len(), 1);
    let record = &load(&cas_root, "cas-0033")[0];
    assert_eq!(record.state, DbBranchState::PendingDelete);
    assert!(!due_for_sweep(record, true, now + Duration::seconds(10)));
    assert!(due_for_sweep(
        record,
        true,
        now + Duration::seconds(RETRY_AFTER_SECS + 1)
    ));
    let flags = gc_flags(&load_all(&cas_root), |_| true, now);
    assert!(flags[0].contains("deletion pending"), "{flags:?}");
}

#[test]
fn a_worker_close_queues_the_deletion_for_the_supervisor() {
    let (_tmp, cas_root, worktree) = setup();
    let now = Utc::now();
    let record = DbBranchRecord {
        task_id: "cas-0033".to_string(),
        name: "cas-cas-0033-1".to_string(),
        branch_id: "br-new-1".to_string(),
        project_id: "proj-1".to_string(),
        parent_id: "br-dev".to_string(),
        parent_name: "dev".to_string(),
        worktree: worktree.clone(),
        env_file: worktree.join(ENV_FILE),
        created_at: now,
        expires_at: now + Duration::hours(TTL_HOURS),
        state: DbBranchState::Live,
        deleted_at: None,
        last_attempt_at: None,
        last_error: None,
        env_sha256: None,
    };
    save(&cas_root, "cas-0033", &[record.clone()]).unwrap();
    assert!(
        !due_for_sweep(&record, false, now),
        "a live branch of a live task stays"
    );
    assert!(due_for_sweep(&record, true, now), "its task ended");
    let marked = mark_pending_delete(&cas_root, "cas-0033").unwrap();
    assert_eq!(marked.len(), 1);
    let queued = &load(&cas_root, "cas-0033")[0];
    assert!(due_for_sweep(queued, false, now));
    // TTL and a vanished worktree are flagged by gc_report.
    let mut expired = record;
    expired.worktree = worktree.join("gone");
    expired.expires_at = now - Duration::hours(1);
    let flags = gc_flags(&[("cas-0033".to_string(), vec![expired])], |_| false, now);
    assert!(
        flags[0].contains("TTL") && flags[0].contains("is gone"),
        "{flags:?}"
    );
}

#[test]
fn a_worker_caller_is_refused() {
    let error = role_gate(false, "db_branch_create").unwrap_err();

    assert!(error.contains("blocker=true"), "{error}");
    assert!(role_gate(true, "db_branch_create").is_ok());
}

#[test]
fn ledger_paths_reject_path_like_task_ids() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(ledger_path(tmp.path(), "../escape").is_err());
    assert!(ledger_path(tmp.path(), "").is_err());
    assert!(ledger_path(tmp.path(), "cas-0033").is_ok());
}

/// cas-b3b4a: branch work through a fake `neonctl`, with the key in the
/// environment and never in argv.
#[cfg(unix)]
#[tokio::test]
async fn cas_b3b4a_neonctl_backs_branch_calls_without_a_key_in_argv() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    let program = dir.path().join("neonctl");
    std::fs::write(
        &program,
        format!(
            r#"#!/usr/bin/env python3
import json, os, sys
argv = sys.argv[1:]
with open({log:?}, "a") as handle:
    handle.write(json.dumps({{"argv": argv, "key": os.environ.get("NEON_API_KEY")}}) + "\n")
if argv[:2] == ["branches", "list"]:
    print(json.dumps([{{"id": "br-main", "name": "main", "default": True}}]))
elif argv[:2] == ["branches", "create"]:
    name = argv[argv.index("--name") + 1]
    print(json.dumps({{"branch": {{"id": "br-new", "name": name, "default": False}}}}))
elif argv[0] == "connection-string":
    print("postgresql://user:pass@host/db")
else:
    print("{{}}")
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cli = NeonCli { program, api_key: Some("napi_secret".into()) };

    let branches = cli.list_branches("proj").await.unwrap();
    assert_eq!(branches[0].id, "br-main");
    assert!(branches[0].is_default);
    let created = cli.create_branch("proj", "cas-x-1", "br-dev").await.unwrap();
    assert_eq!(created.id, "br-new");
    assert_eq!(
        cli.connection_string("proj", "br-new").await.unwrap(),
        "postgresql://user:pass@host/db"
    );
    cli.delete_branch("proj", "br-new").await.unwrap();

    let calls: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(calls.len(), 4);
    for call in &calls {
        assert_eq!(call["key"], "napi_secret", "the key travels in the environment");
        assert!(!call["argv"].to_string().contains("napi_secret"), "never in argv: {call}");
    }
    let create = calls[1]["argv"].to_string();
    for expected in ["--parent", "br-dev", "--suspend-timeout", "300", "--cu"] {
        assert!(create.contains(expected), "{expected} missing from {create}");
    }
}

/// cas-6a52: with no key and no stored neonctl login, neonctl would fall into
/// browser OAuth. The call refuses by code without launching it; a stored
/// login lets it run, under `CI` so it still cannot start interactive auth.
#[cfg(unix)]
#[tokio::test]
async fn cas_6a52_no_key_and_no_stored_login_refuses_before_neonctl_launches() {
    use std::os::unix::fs::PermissionsExt as _;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    let program = dir.path().join("neonctl");
    std::fs::write(
        &program,
        format!(
            "#!/usr/bin/env python3\nimport os\nopen({log:?}, 'a').write(os.environ.get('CI', '') + '\\n')\nprint('[]')\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cli = NeonCli { program, api_key: None };

    let refused = cli.list_branches("proj").await.unwrap_err();
    assert!(refused.starts_with(NO_NEON_CREDENTIAL), "{refused}");
    assert!(!log.exists(), "neonctl must not launch without a credential");

    let login = env.home().join(".config/neonctl");
    std::fs::create_dir_all(&login).unwrap();
    std::fs::write(login.join("credentials.json"), "{}").unwrap();
    assert!(cli.list_branches("proj").await.unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(&log).unwrap().trim(), "1");
}

#[tokio::test]
async fn the_read_only_login_grants_select_only_and_keeps_no_owner_connection() {
    let (_tmp, cas_root, _worktree) = setup();
    let api = neon();
    let now = Utc::now();
    assert!(readonly_due(None, &binding()));
    let record = provision_readonly(&api, &cas_root, &binding(), now).await.unwrap();

    // The script ran once, as the owner, and grants nothing but SELECT, USAGE and CONNECT.
    let ran = api.sql.lock().unwrap().clone();
    assert_eq!(ran.len(), 1);
    let (connection, sql) = &ran[0];
    assert_eq!(connection, CONNECTION);
    let verbs: Vec<&str> = sql
        .match_indices("GRANT ")
        .filter_map(|(at, _)| sql[at + "GRANT ".len()..].split_whitespace().next())
        .collect();
    assert!(
        verbs.contains(&"SELECT") && verbs.iter().all(|verb| matches!(*verb, "SELECT" | "USAGE" | "CONNECT")),
        "{verbs:?}"
    );
    assert!(sql.contains("SET default_transaction_read_only = on"));
    assert!(sql.contains("RAISE EXCEPTION"), "the script verifies the role before it commits");

    // The record is the read-only login on the owner's host, never the owner's login.
    let login = url::Url::parse(&record.url).unwrap();
    assert!(is_readonly_role(login.username()), "{}", login.username());
    assert_eq!(login.host_str(), Some("ep-x.neon.tech"));
    assert_eq!(login.query(), Some("sslmode=require"));
    assert!(sql.contains(login.password().unwrap()), "the script sets the password the record holds");
    assert_eq!(load_readonly(&cas_root), Some(record.clone()));
    let stored = std::fs::read_to_string(cas_root.join("db-readonly.json")).unwrap();
    assert!(!stored.contains("s3cret") && !stored.contains("owner"), "{stored}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(cas_root.join("db-readonly.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert!(load_all(&cas_root).is_empty(), "the login is not read as a task ledger");

    // One login per production branch; a project with none gets nothing.
    assert!(!readonly_due(Some(&record), &binding()));
    // A login made before per-root roles is on the shared `cas_readonly` the hook refuses: made again.
    let shared = ReadonlyRecord { url: record.url.replacen(login.username(), "cas_readonly", 1), ..record.clone() };
    assert!(readonly_due(Some(&shared), &binding()));
    let other_project = NeonProjectBinding { project_id: "proj-2".into(), ..binding() };
    assert!(readonly_due(Some(&record), &other_project));
    let no_production = NeonProjectBinding { labels: vec![("staging".into(), "br-staging".into())], ..binding() };
    assert!(!readonly_due(None, &no_production));
    assert!(provision_readonly(&api, &cas_root, &no_production, now).await.is_err());
    assert_eq!(api.sql.lock().unwrap().len(), 1, "no production branch, no script");
}

/// cas-c70f: soundwave and prowl each provision the same production branch. A shared role name
/// let the second `ALTER ROLE` re-key the first's password, so its recorded login stopped
/// authenticating. The stub's server is the scripts replayed: each role holds the password the
/// last script set on it.
#[tokio::test]
async fn a_second_roots_provision_leaves_the_first_roots_read_only_login_valid() {
    let (_first_tmp, first_root, _) = setup();
    let (_second_tmp, second_root, _) = setup();
    let api = neon();
    let now = Utc::now();
    let first = provision_readonly(&api, &first_root, &binding(), now).await.unwrap();
    let second = provision_readonly(&api, &second_root, &binding(), now).await.unwrap();

    let constant = |sql: &str, name: &str| {
        let after = sql.split_once(&format!("{name} constant text := '")).unwrap().1;
        after[..after.find('\'').unwrap()].to_string()
    };
    let held: std::collections::HashMap<String, String> = api
        .sql
        .lock()
        .unwrap()
        .iter()
        .map(|(_, sql)| (constant(sql, "ro"), constant(sql, "pw")))
        .collect();
    let login = |record: &ReadonlyRecord| url::Url::parse(&record.url).unwrap();
    assert_eq!(held.len(), 2, "each root has its own role");
    for record in [&first, &second] {
        let url = login(record);
        assert!(is_readonly_role(url.username()), "{}", url.username());
        assert_eq!(held.get(url.username()).map(String::as_str), url.password(), "{}", url.username());
    }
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

#[test]
fn the_owner_is_the_role_that_is_not_a_read_only_login_or_a_data_api_role() {
    assert_eq!(pick_owner_role(&["cas_readonly", "neondb_owner"]).as_deref(), Some("neondb_owner"));
    assert_eq!(pick_owner_role(&["cas_readonly_0a1b2c3d", "cas_readonly", "app_owner"]).as_deref(), Some("app_owner"));
    assert_eq!(pick_owner_role(&["authenticator", "neondb_owner", "anonymous", "authenticated"]).as_deref(), Some("neondb_owner"));
    assert_eq!(pick_owner_role(&["neondb_owner", "app_owner"]).as_deref(), Some("neondb_owner"));
    assert_eq!(pick_owner_role(&["cas_readonly", "app_owner", "reporting"]), None, "no way to tell the owner apart");
    assert_eq!(pick_owner_role(&["cas_readonly"]), None);
}
