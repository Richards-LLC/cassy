use super::test_support::*;
use super::*;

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

#[test]
fn the_owner_is_the_role_that_is_not_a_read_only_login_or_a_data_api_role() {
    assert_eq!(pick_owner_role(&["cas_readonly", "neondb_owner"]).as_deref(), Some("neondb_owner"));
    assert_eq!(pick_owner_role(&["cas_readonly_0a1b2c3d", "cas_readonly", "app_owner"]).as_deref(), Some("app_owner"));
    assert_eq!(pick_owner_role(&["authenticator", "neondb_owner", "anonymous", "authenticated"]).as_deref(), Some("neondb_owner"));
    assert_eq!(pick_owner_role(&["neondb_owner", "app_owner"]).as_deref(), Some("neondb_owner"));
    assert_eq!(pick_owner_role(&["cas_readonly", "app_owner", "reporting"]), None, "no way to tell the owner apart");
    assert_eq!(pick_owner_role(&["cas_readonly"]), None);
}
