//! End-to-end coverage for the native multi-project update sweep (cas-4ee9).

use assert_cmd::Command;
use cas::hybrid_search::{SearchIndex, SearchOptions};
use cas::types::Entry;
use std::path::{Path, PathBuf};
use tantivy::directory::{Directory, META_LOCK};
use tempfile::TempDir;

#[path = "common/mod.rs"]
mod common;

fn cas_cmd(root: &Path) -> Command {
    let mut cmd = Command::new(cas::test_paths::cas_binary());
    let home = root.join(".test-home");
    let xdg = root.join(".test-xdg-config");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg).unwrap();
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("CAS_") {
            cmd.env_remove(key);
        }
    }
    if let Some(host_home) = std::env::var_os("HOME") {
        cmd.env("CAS_TEST_PROTECTED_HOME", host_home);
    }
    cmd.env("HOME", home).env_remove("CODEX_HOME")
        // This exact disposable root also contains project hooks.json files.
        .env("CAS_TEST_CODEX_CONFIG_ROOT", root)
        .env("XDG_CONFIG_HOME", xdg)
        .env_remove("CAS_ROOT")
        .env("CAS_SKIP_FACTORY_TOOLING", "1");
    cmd
}

fn init_project(root: &Path, project: &Path) {
    std::fs::create_dir_all(project).unwrap();
    let git = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(project)
        .status()
        .expect("initialize fixture Git root");
    assert!(git.success(), "initialize fixture Git root");
    cas_cmd(root)
        .current_dir(project)
        .args(["init", "--yes"])
        .assert()
        .success();
}

fn worker_skill(project: &Path) -> PathBuf {
    project.join(".claude/skills/cas-worker/SKILL.md")
}

fn refresh_receipt(stdout: &[u8]) -> serde_json::Value {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value.get("projects").is_some())
        .expect("all-projects JSON receipt")
}

fn seed_stray_memory(project: &Path) -> String {
    let cas_root = project.join(".cas");
    let store = cas::store::open_store(&cas_root).expect("open project store");
    let entry = Entry::new(
        "legacy-update-memory".to_string(),
        "legacy update repair makes this memory searchable".to_string(),
    );
    store.add(&entry).expect("add entry");
    SearchIndex::open(&cas_root.join("index"))
        .expect("open legacy index")
        .index_entry(&entry)
        .expect("seed legacy index");
    store
        .mark_indexed(&entry.id)
        .expect("mark entry indexed in legacy root");
    entry.id
}

#[test]
fn all_projects_dry_run_is_non_mutating_then_syncs_every_discovered_project() {
    let temp = TempDir::new_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let root = temp.path();
    let projects = root.join("projects");
    let first = projects.join("first");
    let second = projects.join("nested/second");
    for project in [&first, &second] {
        init_project(root, project);
        for args in [
            &["branch", "-M", "main"][..],
            &["config", "init.defaultBranch", "main"],
            &[
                "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                "commit", "--allow-empty", "-qm", "project baseline",
            ],
            &["checkout", "-qb", "repair/sweep"],
        ] {
            let status = std::process::Command::new("git").current_dir(project).args(args).status().unwrap();
            assert!(status.success(), "git {args:?}");
        }
    }

    let missing = worker_skill(&first);
    std::fs::remove_file(&missing).unwrap();

    let dry = cas_cmd(root)
        .current_dir(root)
        .env("CAS_ROOT", first.join(".cas"))
        .env("CAS_PROJECT_ROOTS", &projects)
        .args(["update", "--all-projects", "--dry-run"])
        .assert()
        .success();
    let dry_out = String::from_utf8_lossy(&dry.get_output().stdout);
    assert!(
        dry_out.contains("projects/first") && dry_out.contains("nested/second"),
        "output was:\n{dry_out}"
    );
    assert!(dry_out.contains("DRY RUN"), "output was:\n{dry_out}");
    assert!(!missing.exists(), "dry run must not restore deleted skills");

    let synced = cas_cmd(root)
        .current_dir(root)
        .env("CAS_ROOT", first.join(".cas"))
        .env("CAS_PROJECT_ROOTS", &projects)
        .args(["update", "--all-projects"])
        .assert()
        .success();
    let synced_out = String::from_utf8_lossy(&synced.get_output().stdout);
    assert!(
        missing.is_file(),
        "native sweep must restore the stale builtin"
    );
    let json = cas_cmd(root)
        .current_dir(root)
        .env("CAS_ROOT", first.join(".cas"))
        .env("CAS_PROJECT_ROOTS", &projects)
        .env("CAS_UPDATE_JOBS", "2")
        .args(["--json", "update", "--all-projects"])
        .assert()
        .success();
    let receipt = refresh_receipt(&json.get_output().stdout);
    assert_eq!(receipt["refresh_status"], "complete", "{receipt}");
    let refreshed = receipt["projects"].as_array().expect("projects array");
    assert_eq!(refreshed.len(), 2, "receipt was: {receipt}");
    assert_eq!(receipt["timing"]["jobs"], 2, "{receipt}");
    assert_eq!(receipt["timing"]["worker_projects"], 2, "{receipt}");
    for project in refreshed {
        assert!(project["phase_seconds"]["total"].is_f64(), "{project}");
    }
    // pin: the machine receipt must preserve the advisory unlinked disposition.
    const UNLINKED: &str = "skipped: not cloud-linked";
    for project in refreshed {
        for phase in ["membership", "cloud_sync"] {
            assert_eq!(
                project[phase].as_str(),
                Some(UNLINKED),
                "{phase}: {project}"
            );
        }
    }
    assert!(
        !synced_out.contains("Syncing .claude files")
            && !synced_out.contains("[OK] Schema up to date")
            && !synced_out.contains("built-ins up to date"),
        "compact output must suppress successful phase details; output was:\n{synced_out}"
    );

    let verbose = cas_cmd(root)
        .current_dir(root)
        .env("CAS_ROOT", first.join(".cas"))
        .env("CAS_PROJECT_ROOTS", &projects)
        .env("CAS_UPDATE_JOBS", "2")
        .args(["update", "--all-projects", "-v"])
        .assert()
        .success();
    let verbose_out = String::from_utf8_lossy(&verbose.get_output().stdout);
    assert!(
        verbose_out.contains("time: migration") && verbose_out.contains("at a time"),
        "verbose output must time every project and the sweep; output was:\n{verbose_out}"
    );
}

/// cas-c738: the hidden `--refresh-project` route belongs to the sweep. A
/// factory worker is refused it like every other host-wide mode, whichever
/// checkout it names, and nobody outside the sweep can call it, before
/// anything is written there.
#[test]
fn only_the_sweep_can_refresh_another_checkout_through_refresh_project() {
    let temp = TempDir::new_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let root = temp.path();
    let other = root.join("projects/other");
    init_project(root, &other);
    let missing = worker_skill(&other);
    std::fs::remove_file(&missing).unwrap();
    let own_worktree = root.join("own-worktree");
    std::fs::create_dir_all(&own_worktree).unwrap();
    let receipt_file = root.join("receipt.json");

    let refresh = |extra: &[&str]| {
        let mut cmd = cas_cmd(root);
        cmd.current_dir(&own_worktree)
            .args(["update", "--refresh-project"])
            .arg(&other)
            .arg("--project-receipt")
            .arg(&receipt_file)
            .args(extra);
        cmd
    };
    for extra in [&[][..], &["--check"]] {
        refresh(extra)
            .env("CAS_AGENT_ROLE", "worker")
            .env("CAS_CLONE_PATH", &own_worktree)
            .assert()
            .failure();
    }
    assert!(!receipt_file.exists(), "a refused worker writes no receipt");
    assert!(!missing.exists(), "a refused worker restores nothing in another checkout");

    // Nor may anyone else call the route directly: only the sweep's own
    // workers hold its token.
    refresh(&[]).assert().failure();
    assert!(!receipt_file.exists(), "a direct call writes no receipt");
    assert!(!missing.exists(), "a direct call restores nothing");
}

/// cas-9d5c: the sweep used to stop descending at the first directory carrying
/// a `.cas/`, so a project nested inside another project was invisible, and the
/// user-level store was never migrated at all — while the banner still reported
/// a clean run.
#[test]
fn all_projects_refreshes_nested_projects_and_the_user_level_store() {
    let temp = TempDir::new_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let root = temp.path();
    let projects = root.join("projects");
    let parent = projects.join("workspace");
    let nested = parent.join("inner");
    init_project(root, &parent);
    init_project(root, &nested);
    // A `.cas/` with no store: nothing to migrate, so it must be listed rather
    // than silently dropped from the receipt.
    std::fs::create_dir_all(projects.join("storeless/.cas")).unwrap();
    std::fs::write(
        projects.join("storeless/.cas/config.toml"),
        "[project]\ncanonical_id = \"storeless\"\n",
    )
    .unwrap();

    let json = cas_cmd(root)
        .current_dir(root)
        .env("CAS_ROOT", parent.join(".cas"))
        .env("CAS_PROJECT_ROOTS", &projects)
        .args(["--json", "update", "--all-projects"])
        .assert()
        .success();
    let receipt = refresh_receipt(&json.get_output().stdout);
    assert_eq!(receipt["refresh_status"], "partial", "{receipt}");

    let stores = receipt["projects"]
        .as_array()
        .expect("projects array")
        .iter()
        .map(|project| project["store"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(stores.len(), 2, "{stores:?}");
    for suffix in ["workspace/.cas", "workspace/inner/.cas"] {
        assert!(stores.iter().any(|store| store.ends_with(suffix)), "{stores:?}");
    }
    let skipped = receipt["skipped_unregistered"].as_array().unwrap();
    assert_eq!(skipped.len(), 1, "{receipt}");
    assert_eq!(skipped[0]["project"], projects.join("storeless").to_str().unwrap());
    assert_eq!(
        receipt["user_level_store"]["store"]
            .as_str()
            .expect("user-level store path"),
        root.join(".test-home/.cas").to_string_lossy(),
        "receipt was: {receipt}"
    );
    let user_status = receipt["user_level_store"]["status"].as_str().unwrap();
    assert_eq!(user_status.split_once(':').map(|(status, _)| status), Some("ok"));
}

/// cas-9d5c: the user-level store must be migrated by the sweep, not merely
/// mentioned. Before this fix `~/.cas` only received the builtin distribution,
/// so on the reporting host it sat at schema 248 with 6 pending migrations
/// while the banner claimed every project was refreshed.
#[test]
fn all_projects_runs_migrations_against_the_user_level_store() {
    let temp = TempDir::new_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let root = temp.path();
    let home = root.join(".test-home");
    let projects = root.join("projects");
    let project = projects.join("demo");
    init_project(root, &project);
    // Make `$HOME/.cas` a real store rather than the bare known-repo registry.
    // `cas init` guards the home directory, which is exactly the distinction
    // this phase exists to honour: the user-level store is host state.
    std::fs::create_dir_all(&home).unwrap();
    cas_cmd(root)
        .current_dir(&home)
        .args(["init", "--yes", "--allow-non-project"])
        .assert()
        .success();

    let update = cas_cmd(root)
        .current_dir(root)
        .env("CAS_ROOT", project.join(".cas"))
        .env("CAS_PROJECT_ROOTS", &projects)
        .args(["--json", "update", "--all-projects"])
        .assert()
        .success();
    let output = String::from_utf8_lossy(&update.get_output().stdout);

    let documents = output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<serde_json::Value>(line))
        .collect::<Result<Vec<_>, _>>()
        .unwrap_or_else(|error| panic!("stdout is not JSON documents ({error}):\n{output}"));
    assert_eq!(documents.len(), 1, "--json must print one document:\n{output}");
    let receipt = &documents[0];
    assert!(receipt.get("refresh_binary_version").is_some(), "{receipt}");
    let user_store = home.join(".cas").to_string_lossy().into_owned();
    let migrated_user_store = receipt["user_level_store"]["phase_documents"]["migration"]
        .as_array()
        .is_some_and(|documents| {
            documents.iter().any(|value| {
                value.get("schema_status").is_some() && value["store"].as_str() == Some(&user_store)
            })
        });
    assert!(
        migrated_user_store,
        "no nested schema_status document names the user-level store {user_store}:\n{output}"
    );
    assert!(
        receipt["projects"][0]["phase_documents"]["migration"]
            .as_array()
            .is_some_and(|documents| !documents.is_empty()),
        "each project's migration document is nested under its phase:\n{output}"
    );
    assert!(
        !output.contains(&format!("\"project\":\"{}\"", home.to_string_lossy())),
        "the home directory must never appear as a project:\n{output}"
    );
}

#[test]
fn all_projects_repairs_stray_search_roots_and_reports_clean_projects() {
    let temp = TempDir::new_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let root = temp.path();
    let projects = root.join("projects");
    let stranded = projects.join("stranded");
    let clean = projects.join("clean");
    init_project(root, &stranded);
    init_project(root, &clean);
    let entry_id = seed_stray_memory(&stranded);

    let update = cas_cmd(root)
        .current_dir(root)
        .env("CAS_ROOT", stranded.join(".cas"))
        .env("CAS_PROJECT_ROOTS", &projects)
        .args(["update", "--all-projects"])
        .assert()
        .success();
    let output = String::from_utf8_lossy(&update.get_output().stdout);
    assert!(
        output.contains("clean") && output.contains("stranded"),
        "both projects must be reported:\n{output}"
    );
    assert!(
        !output.contains("[OK] search index:"),
        "successful phase details must stay out of compact output:\n{output}"
    );
    assert!(
        !stranded.join(".cas/index/meta.json").exists(),
        "the legacy Tantivy root must be retired"
    );

    let store = cas::store::open_store(&stranded.join(".cas")).expect("reopen store");
    let entries = store.list().expect("list entries");
    let hits = SearchIndex::open(&cas::hybrid_search::tantivy_index_dir(
        &stranded.join(".cas"),
    ))
    .expect("open canonical index")
    .search(
        &SearchOptions {
            query: "legacy update repair".to_string(),
            ..Default::default()
        },
        &entries,
    )
    .expect("search repaired index");
    assert_eq!(
        hits.first().map(|hit| hit.id.as_str()),
        Some(entry_id.as_str()),
        "the stranded memory must be searchable after update"
    );
}

#[test]
fn all_projects_warns_on_a_held_legacy_lock_but_still_succeeds() {
    let temp = TempDir::new_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let root = temp.path();
    let projects = root.join("projects");
    let project = projects.join("busy");
    init_project(root, &project);
    seed_stray_memory(&project);

    let legacy = tantivy::Index::open_in_dir(project.join(".cas/index")).unwrap();
    let _held = legacy
        .directory()
        .acquire_lock(&META_LOCK)
        .expect("hold legacy metadata lock");
    let update = cas_cmd(root)
        .current_dir(root)
        // Pin the current project to the fixture so discovery never walks up
        // from the fixture into the real user-level ~/.cas.
        .env("CAS_ROOT", project.join(".cas"))
        .env("CAS_PROJECT_ROOTS", &projects)
        .args(["--json", "update", "--all-projects"])
        .assert()
        .success();
    let receipt = refresh_receipt(&update.get_output().stdout);
    assert_eq!(receipt["refresh_status"], "partial", "{receipt}");
    let search_index = receipt["projects"][0]["search_index"].as_str().unwrap();
    assert_eq!(search_index.split_once(':').map(|(status, _)| status), Some("warning"));
}

fn open_project_db(project: &Path) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(project.join(".cas/cas.db")).expect("open project store");
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .expect("busy timeout");
    conn
}

fn column_exists(conn: &rusqlite::Connection, table: &str, column: &str) -> bool {
    conn.query_row(
        &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
        [column],
        |row| row.get::<_, i64>(0),
    )
    .expect("read table info")
        > 0
}

/// cas-91a3: m260 refused by another process's write lock must stop that
/// project's later phases with one message naming the holders. Before the
/// fix the skills phase still ran and died on "no such column: origin_project".
#[test]
fn all_projects_skips_later_phases_when_a_held_write_lock_blocks_migration() {
    let temp = TempDir::new_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let root = temp.path();
    let projects = root.join("projects");
    let project = projects.join("locked");
    init_project(root, &project);
    {
        // The store as a 3.34 session left it: m260 not yet applied.
        let conn = open_project_db(&project);
        conn.execute_batch(
            "ALTER TABLE rules DROP COLUMN origin_project;
             ALTER TABLE entries DROP COLUMN origin_project;
             DELETE FROM cas_migrations WHERE id >= 260;",
        )
        .expect("rewind the store to before m260");
    }

    // Another session holds the WAL writer for the whole update.
    let holder = open_project_db(&project);
    holder
        .execute_batch("BEGIN IMMEDIATE")
        .expect("hold the store's write lock");
    let update = cas_cmd(root)
        .current_dir(root)
        .env("CAS_ROOT", project.join(".cas"))
        .env("CAS_PROJECT_ROOTS", &projects)
        .args(["update", "--all-projects"])
        .assert()
        .failure();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&update.get_output().stdout),
        String::from_utf8_lossy(&update.get_output().stderr)
    );
    holder
        .execute_batch("ROLLBACK")
        .expect("release the write lock");
    drop(holder);

    assert!(
        !output.contains("no such column"),
        "a stale store must never reach a phase that reads the new schema:\n{output}"
    );
    assert!(
        output.contains("database is locked"),
        "the migration failure names its cause:\n{output}"
    );
    assert!(
        output.contains(&format!("pid {}", std::process::id())),
        "the process holding the store is named:\n{output}"
    );
    assert!(
        output.contains("stop the Cassy sessions in") && output.contains("rerun `cas update`"),
        "the message says what to do:\n{output}"
    );
    assert_eq!(
        output.matches("stop the Cassy sessions in").count(),
        1,
        "one actionable message, not one per skipped phase:\n{output}"
    );

    // With the session gone, the same command converges.
    cas_cmd(root)
        .current_dir(root)
        .env("CAS_ROOT", project.join(".cas"))
        .env("CAS_PROJECT_ROOTS", &projects)
        .args(["update", "--all-projects"])
        .assert()
        .success();
    let conn = open_project_db(&project);
    assert!(column_exists(&conn, "rules", "origin_project"));
    assert!(column_exists(&conn, "entries", "origin_project"));
}

/// cas-3af4: a legacy store (entries, rules, metadata and sessions only; no
/// task table, no migration ledger, user_version 0, rules without
/// operator_authority) used to be called "not initialized": its migration
/// phase reported ok and the skills phase failed on "no such column:
/// operator_authority". It is migrated first now, and the refresh succeeds.
#[test]
fn all_projects_migrates_a_legacy_store_before_reading_its_rules() {
    let temp = TempDir::new_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let root = temp.path();
    let projects = root.join("projects");
    let project = projects.join("legacy");
    init_project(root, &project);
    for name in ["cas.db", "cas.db-wal", "cas.db-shm"] {
        let _ = std::fs::remove_file(project.join(".cas").join(name));
    }
    {
        let legacy = cas_store::ENTRIES_RULES_SCHEMA
            .lines()
            .filter(|line| {
                !line.contains("operator_authority") && !line.contains("cas-5372")
                    && !line.trim_start().starts_with("origin_project ")
                    && !line.trim_start().starts_with("stakeholder ")
            })
            .collect::<Vec<_>>()
            .join("\n")
            .replace(",\n);", "\n);");
        assert!(!legacy.contains("origin_project") && !legacy.contains("operator_authority"));
        let conn = open_project_db(&project);
        conn.execute_batch(&legacy)
            .expect("create the legacy entries/rules-only store");
        assert!(!column_exists(&conn, "rules", "operator_authority"));
        assert!(!column_exists(&conn, "rules", "origin_project"));
        assert!(!column_exists(&conn, "entries", "origin_project"));
        assert!(!column_exists(&conn, "rules", "stakeholder"));
    }

    let update = cas_cmd(root)
        .current_dir(root)
        .env("CAS_ROOT", project.join(".cas"))
        .env("CAS_PROJECT_ROOTS", &projects)
        .args(["update", "--all-projects"])
        .assert()
        .success();
    let output = String::from_utf8_lossy(&update.get_output().stdout);
    assert!(
        !output.contains("no such column") && !output.contains("not initialized"),
        "the legacy store is migrated, not skipped or read stale:\n{output}"
    );

    let conn = open_project_db(&project);
    assert!(column_exists(&conn, "rules", "operator_authority"));
    assert!(column_exists(&conn, "rules", "origin_project"));
    assert!(column_exists(&conn, "entries", "origin_project"));
    assert!(column_exists(&conn, "rules", "stakeholder"));
    let tasks: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name = 'tasks'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tasks, 1, "the missing task table is installed");
}

#[tokio::test]
async fn only_throttled_team_pulls_repeat() {
    use cas::types::{Task, TaskStatus};
    use common::{TEST_TEAM, make_cloud_config};
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let temp = TempDir::new_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let root = temp.path();
    let projects = root.join("projects");
    let names = ["done", "recover", "refused", "conflict"];
    for name in names {
        init_project(root, &projects.join(name));
    }
    // Fixture credentials belong in a temp directory. Restore TMPDIR
    // before discovery, which deliberately skips the system temp tree.
    let system_temp = std::env::temp_dir();
    env.set("TMPDIR", root);
    let server = MockServer::start().await;
    let cloud = make_cloud_config(server.uri());
    let mut registrations = Vec::new();
    for name in names {
        let store = projects.join(name).join(".cas");
        cas::cloud::set_canonical_id_in_config_toml(&store, name).unwrap();
        cloud.save_to_cas_dir(&store).unwrap();
        registrations.push(json!({"id": name, "canonical_id": name, "name": name,
            "contributor_count": 1, "memory_count": 0}));
    }
    env.set("TMPDIR", system_temp);
    let tasks = cas::store::open_task_store_local(&projects.join("conflict/.cas")).unwrap();
    let mut task = Task::new("cas-guard".into(), "pending merge".into());
    task.origin_project = Some("conflict".into());
    task.status = TaskStatus::AwaitingMerge;
    tasks.add(&task).unwrap();
    task.status = TaskStatus::Closed;
    task.updated_at -= chrono::Duration::minutes(1);
    task.closed_at = Some(task.updated_at);
    let mut stale = serde_json::to_value(&task).unwrap();
    stale["project_id"] = json!("conflict");

    Mock::given(path("/api/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"teams": []})))
        .mount(&server).await;
    Mock::given(path(format!("/api/teams/{TEST_TEAM}/projects")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"projects": registrations})))
        .mount(&server).await;
    // The protected memory POST precedes each pull. Retrying a whole sync
    // would send it again, even when the project has no pending task writes.
    Mock::given(method("POST")).and(path("/api/sync/memory"))
        .respond_with(ResponseTemplate::new(404))
        .expect(4).mount(&server).await;
    let pull = |name: &str| Mock::given(method("GET"))
        .and(path(format!("/api/teams/{TEST_TEAM}/sync/pull")))
        .and(query_param("project_id", name));
    let limited = ResponseTemplate::new(429).insert_header("Retry-After", "0");
    pull("recover").respond_with(limited.clone()).up_to_n_times(1)
        .with_priority(1).expect(1).mount(&server).await;
    pull("refused").respond_with(limited).expect(3).mount(&server).await;
    for name in ["done", "recover", "conflict"] {
        let rows = if name == "conflict" { vec![&stale] } else { vec![] };
        pull(name).respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tasks": rows, "pulled_at": "2026-12-01T00:00:00Z"
        }))).expect(1).mount(&server).await;
    }

    let mut cmd = cas_cmd(root);
    cmd.current_dir(root)
        .env("CAS_ROOT", projects.join("done/.cas"))
        .env("CAS_PROJECT_ROOTS", &projects)
        .env("CAS_UPDATE_JOBS", "2")
        .args(["--json", "update", "--all-projects"]);
    let output = tokio::task::spawn_blocking(move || cmd.assert().failure()).await.unwrap();
    let receipt = refresh_receipt(&output.get_output().stdout);
    let refreshed = receipt["projects"].as_array().unwrap();
    assert_eq!(refreshed.len(), names.len());
    for (name, expected) in [
        ("done", "ok:"), ("recover", "ok:"), ("refused", "status 429"),
        ("conflict", "lifecycle_timestamp"),
    ] {
        let row = refreshed.iter().find(|row| row["project"] == json!(projects.join(name))).unwrap();
        assert!(row["cloud_sync"].as_str().unwrap().contains(expected), "{row}");
    }
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::AwaitingMerge);
}

/// cas-0b93: a pull may wait up to 130 s for a busy database, and a sweep
/// holds its workers' output until they exit. The worker leaves a file for the
/// sweep's progress line after the first long wait, then finishes the pull.
#[tokio::test]
async fn a_worker_reports_a_busy_database_while_its_pull_waits() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method, matchers::path};
    // Fixture cloud credentials may only be written under the temp directory.
    let temp = TempDir::new().unwrap();
    let root = temp.path().to_path_buf();
    let project = root.join("projects/busy");
    init_project(&root, &project);
    let store = project.join(".cas");
    cas::cloud::set_canonical_id_in_config_toml(&store, "busy").unwrap();

    let server = MockServer::start().await;
    let mut entry = serde_json::to_value(Entry::new("mem-busy".into(), "cloud".into())).unwrap();
    entry["project_id"] = serde_json::json!("busy");
    entry["origin_project"] = serde_json::json!("busy");
    let db = store.join("cas.db");
    Mock::given(method("GET"))
        .and(path("/api/sync/pull"))
        .respond_with(move |_: &wiremock::Request| {
            // Another process writes for 7 s, starting while Cloud answers.
            let holder = rusqlite::Connection::open(&db).unwrap();
            holder.execute_batch("BEGIN IMMEDIATE").unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(7));
                holder.execute_batch("COMMIT").unwrap();
            });
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [entry], "pulled_at": "2026-12-01T01:00:00Z",
            }))
        })
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let mut cloud = cas::cloud::CloudConfig::default();
    cloud.endpoint = server.uri();
    cloud.token = Some("synthetic-test-token".into());
    cloud.save_to_cas_dir(&store).unwrap();

    let sweep = root.join("sweep");
    std::fs::create_dir_all(&sweep).unwrap();
    std::fs::write(sweep.join(".sweep-token"), "token").unwrap();
    let receipt = sweep.join("0.json");
    tokio::task::spawn_blocking(move || {
        cas_cmd(&root)
            .env("CAS_UPDATE_SWEEP_TOKEN", "token")
            .args(["update", "--refresh-project"])
            .arg(&project)
            .arg("--project-receipt")
            .arg(&receipt)
            .assert()
            .success();
    })
    .await
    .unwrap();
    assert!(sweep.join("0.busy").exists(), "the sweep was not told about the wait");
    let entries = cas::store::open_store_local(&store).unwrap();
    assert_eq!(entries.get("mem-busy").unwrap().content, "cloud");
}
