use super::*;

#[test]
fn project_table_plain_uses_phase_glyphs_and_compact_project_names() {
    let receipts = vec![ProjectRefreshReceipt {
        project: PathBuf::from("/home/alice/projects/demo"),
        unregistered: false,
        retired_toml: None,
        migration: ProjectPhase::Ok("v248".to_owned()),
        search_index: ProjectPhase::Warning("busy".to_owned()),
        skills: ProjectPhase::Skipped("not installed".to_owned()),
        membership: ProjectPhase::Ok("2 memberships".to_owned()),
        cloud: ProjectPhase::Failed("timeout".to_owned()),
        details: String::new(),
        documents: Vec::new(),
        timings: Default::default(),
        phase_details: Vec::new(),
    }];

    let output = render_project_table_plain(&receipts, false);

    assert!(output.contains("projects/demo"), "output was:\n{output}");
    assert!(output.contains("✓"), "output was:\n{output}");
    assert!(output.contains("⚠"), "output was:\n{output}");
    assert!(output.contains("✗"), "output was:\n{output}");
    assert!(output.contains("–"), "output was:\n{output}");
    assert!(!output.contains("/home/alice"), "output was:\n{output}");
    let row = output.lines().nth(1).expect("project table row");
    assert!(
        row.contains("timeout"),
        "most severe phase reason missing:\n{output}"
    );
}



/// cas-c738: a refresh worker hands its receipt to the sweep as JSON, so every
/// phase outcome, the retired-config record, the documents and the timings
/// must come back as they went, and an unknown phase name must be refused.
#[test]
fn a_refresh_worker_receipt_round_trips_to_the_sweep() {
    let receipt = ProjectRefreshReceipt {
        project: PathBuf::from("/home/alice/projects/demo"),
        unregistered: true,
        retired_toml: Some(crate::config::ConfigRetirement {
            path: PathBuf::from("/home/alice/projects/demo/.cas/config.toml"),
            status: "repaired",
            removed: vec!["sync.interval".to_owned()],
            backup: Some(PathBuf::from("/home/alice/projects/demo/.cas/config.toml.bak")),
            error: None,
        }),
        migration: ProjectPhase::Ok("v248".to_owned()),
        search_index: ProjectPhase::Planned("rebuild".to_owned()),
        skills: ProjectPhase::Failed("skills dir unreadable".to_owned()),
        membership: ProjectPhase::Skipped("not cloud-linked".to_owned()),
        cloud: ProjectPhase::Warning("4 queued".to_owned()),
        details: "migrated\n".to_owned(),
        phase_details: vec![(true, "a".to_owned()), (false, "b".to_owned())],
        documents: vec![
            ("migration", vec![serde_json::json!({"schema_status": "current"})]),
            ("cloud_sync", Vec::new()),
        ],
        timings: PhaseTimings {
            migration: std::time::Duration::from_millis(1500),
            ..Default::default()
        },
    };

    let wire = serde_json::to_vec(&receipt).unwrap();
    let back: ProjectRefreshReceipt = serde_json::from_slice(&wire).unwrap();

    assert_eq!(
        serde_json::to_value(&back).unwrap(),
        serde_json::to_value(&receipt).unwrap()
    );
    assert_eq!(back.retired_toml.as_ref().map(|r| r.status), Some("repaired"));
    assert_eq!(back.documents[0].0, "migration");
    assert_eq!(back.timings.total(), std::time::Duration::from_millis(1500));

    let mut corrupt: serde_json::Value = serde_json::from_slice(&wire).unwrap();
    corrupt["documents"][0][0] = serde_json::json!("not_a_phase");
    assert!(serde_json::from_value::<ProjectRefreshReceipt>(corrupt).is_err());
}

#[test]
fn non_ok_phase_details_include_phase_summary_when_capture_is_empty() {
    let receipt = ProjectRefreshReceipt {
        project: PathBuf::from("/home/alice/projects/demo"),
        unregistered: false,
        retired_toml: None,
        migration: ProjectPhase::Ok("v248".to_owned()),
        search_index: ProjectPhase::Ok("up to date".to_owned()),
        skills: ProjectPhase::Ok("up to date".to_owned()),
        membership: ProjectPhase::Ok("up to date".to_owned()),
        cloud: ProjectPhase::Warning("12 queued".to_owned()),
        details: String::new(),
        documents: Vec::new(),
        timings: Default::default(),
        phase_details: vec![
            (true, String::new()),
            (true, String::new()),
            (true, String::new()),
            (true, String::new()),
            (false, String::new()),
        ],
    };
    let mut warnings = RepeatedWarningCollector::default();

    let detail = render_project_phase_details(&receipt, false, &mut warnings, "projects/demo");

    assert!(detail.contains(receipt.cloud.detail()));
}

#[test]
fn repeated_warnings_render_once_with_affected_project_count() {
    let mut warnings = RepeatedWarningCollector::default();
    warnings.record_builtin_paths("projects/one", [".claude/skills/cas-worker/SKILL.md"]);
    warnings.record_builtin_paths("projects/two", [".claude/skills/cas-worker/SKILL.md"]);
    warnings.record("Push incomplete; queued rows remain", "projects/one");
    warnings.record("Push incomplete; queued rows remain", "projects/two");

    let output = warnings.render(false);

    assert_eq!(
        output
            .matches("Cassy-managed builtin paths already tracked")
            .count(),
        1,
        "output was:\n{output}"
    );
    assert!(output.contains("2 projects"), "output was:\n{output}");
    assert_eq!(
        output
            .matches("Push incomplete; queued rows remain")
            .count(),
        1
    );
    assert_eq!(
        output.matches(".claude/skills/cas-worker/SKILL.md").count(),
        1
    );
}

#[cfg(unix)]
#[test]
fn capture_phase_collects_both_stdout_and_stderr() {
    // OutputCapture redirects process-global descriptors. Keep this check
    // isolated from the other unit tests so their harness output cannot be
    // mistaken for phase output while the descriptors are redirected.
    static CAPTURE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = CAPTURE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .expect("capture test lock should not be poisoned");

    let (value, output) = capture_phase(true, || {
        let stdout = b"captured stdout\n";
        let stderr = b"captured stderr\n";
        unsafe {
            let _ = libc::write(libc::STDOUT_FILENO, stdout.as_ptr().cast(), stdout.len());
            let _ = libc::write(libc::STDERR_FILENO, stderr.as_ptr().cast(), stderr.len());
        }
        42
    });

    assert_eq!(value, 42);
    assert!(output.contains("captured stdout"), "output was: {output:?}");
    assert!(output.contains("captured stderr"), "output was: {output:?}");
}

/// cas-be05 review: `--json` never runs a phase it cannot capture, because
/// that phase's documents would reach stdout beside the one receipt.
#[cfg(unix)]
#[test]
fn json_phase_is_not_run_when_its_output_cannot_be_captured_cas_be05() {
    let _output_lock = update_output_lock();
    let mut ran = false;
    let ((phase, output, documents), stdout) = capture_phase(true, || {
        capture_phase_documents_with(
            &update_test_cli(true),
            || Err(std::io::Error::other("descriptor limit")),
            || {
                ran = true;
                println!("{{\"leaked\":true}}");
                ProjectPhase::Ok("ran uncaptured".to_owned())
            },
        )
    });
    assert!(!ran, "an uncapturable --json phase must not run");
    assert!(matches!(&phase, ProjectPhase::Failed(_)));
    assert!(output.is_empty() && documents.is_empty());
    assert!(stdout.trim().is_empty(), "nothing reaches stdout: {stdout:?}");
}

#[test]
fn discovery_finds_sibling_projects_below_a_parent_that_is_itself_a_project() {
    // The regression: `~/.cas` exists on every real host, and the scan used to
    // stop at the first ancestor carrying a `.cas` directory. That made the
    // filesystem walk a no-op — home was recorded, the walk returned, and home
    // was then dropped as "not a project", so nothing was ever discovered.
    let guard = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = guard.home().to_path_buf();
    let workspace = home.join("Workspace");
    make_project(&workspace);
    make_project(&workspace.join("alpha"));
    make_project(&workspace.join("beta"));
    make_project(&workspace.join("nested").join("deep"));

    let mut scanned = BTreeSet::new();
    scan_for_projects(&home, MAX_SCAN_DEPTH, &mut scanned);

    for expected in [
        workspace.clone(),
        workspace.join("alpha"),
        workspace.join("beta"),
        workspace.join("nested").join("deep"),
    ] {
        assert!(
            scanned.contains(&expected),
            "{} missing from discovery: {:?}",
            expected.display(),
            scanned
        );
    }
    assert!(!scanned.contains(&home), "host state is not a project root");
}

#[test]
fn scanner_ignores_container_and_home_archive_without_creating_stores() {
    let guard = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = guard.home().to_path_buf();
    let container = home.join("Projects");
    let first = container.join("one");
    let second = container.join("two");
    make_project(&first);
    make_project(&second);
    let archived = home.join("Archive/old");
    make_project(&archived);
    let mut scanned = BTreeSet::new();
    scan_for_projects(&home, MAX_SCAN_DEPTH, &mut scanned);
    assert!(!scanned.contains(&container));
    assert!(scanned.contains(&first));
    assert!(scanned.contains(&second));
    assert!(!scanned.contains(&archived));
    assert!(!container.join(".cas").exists());
}

/// The prowl incident: `~/OrbStack` is an NFS view of the VM disks, 15,471
/// directories and 42 s of a host-wide update, and nothing in it is a project.
#[test]
fn scanner_skips_a_virtual_mount_but_still_finds_the_project_beside_it() {
    let guard = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = guard.home().to_path_buf();
    let orbstack = home.join("OrbStack");
    let in_mount = orbstack.join("docker/volumes/vol");
    let beside = home.join("Workspace/real");
    make_project(&in_mount);
    make_project(&beside);
    discovery_probe::TEST_VIRTUAL_MOUNTS
        .lock()
        .unwrap()
        .push(canonical_path(&orbstack));

    let mut scanned = BTreeSet::new();
    scan_for_projects(&home, MAX_SCAN_DEPTH, &mut scanned);
    assert!(scanned.contains(&beside), "{scanned:?}");
    assert!(!scanned.contains(&in_mount), "walked the mount: {scanned:?}");

    // A mount the operator names as a scan root is theirs to walk.
    let mut named = BTreeSet::new();
    scan_for_projects(&orbstack, MAX_SCAN_DEPTH, &mut named);
    assert!(named.contains(&in_mount), "{named:?}");
}

#[test]
fn refresh_cloud_phases_leave_unlinked_project_unlinked() {
    let guard = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = guard.home().join("time-tracking");
    make_project(&project);
    let cas_root = project.join(".cas");
    assert!(!cas_root.join("cloud.json").exists());
    assert!(matches!(
        refresh_project_membership(&cas_root, false),
        ProjectPhase::Skipped(_)
    ));
    assert!(matches!(
        sync_project_cloud(&cas_root, false, &update_test_cli(false)).0,
        ProjectPhase::Skipped(_)
    ));
    assert!(!cas_root.join("cloud.json").exists());
}

/// cas-625f: a refresh whose pull lost a row said "up to date" and exited 0.
/// The position has moved, so its normal output must show the row.
#[tokio::test]
async fn a_row_the_pull_did_not_save_fails_the_refresh_cas_625f() {
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let _output_lock = update_output_lock();
    for team in [None, Some("550e8400-e29b-41d4-a716-446655440000")] {
        let guard = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = guard.home().join("project");
        let cas_root = crate::store::init_cas_dir(&project).unwrap();
        crate::cloud::set_canonical_id_in_config_toml(&cas_root, "lost-row").unwrap();
        let server = MockServer::start().await;
        let mut lost =
            serde_json::to_value(crate::types::Entry::new("mem-lost".into(), "cloud".into()))
                .unwrap();
        lost["project_id"] = "lost-row".into();
        Mock::given(wiremock::matchers::any())
            .respond_with(move |request: &wiremock::Request| {
                let route = request.url.path();
                let rows = route.ends_with("/sync/pull")
                    && !request.url.query().is_some_and(|query| query.contains("types="));
                let body = if rows {
                    serde_json::json!({"entries": [lost], "pulled_at": "2026-12-01T01:00:00Z"})
                } else if route.ends_with("/projects") {
                    serde_json::json!({"projects": [{"id": "project-1", "canonical_id": "lost-row",
                        "name": "P", "contributor_count": 1, "memory_count": 0}]})
                } else if route.ends_with("/sync/memory") {
                    return ResponseTemplate::new(404);
                } else {
                    serde_json::json!({})
                };
                ResponseTemplate::new(200).set_body_json(body)
            })
            .mount(&server)
            .await;
        let mut cloud = crate::cloud::CloudConfig::default();
        cloud.endpoint = server.uri();
        cloud.token = Some("synthetic-token".into());
        if let Some(team) = team {
            cloud.set_team(team, "fixture-team");
        }
        cloud.save_to_cas_dir(&cas_root).unwrap();
        rusqlite::Connection::open(cas_root.join("cas.db"))
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER fault BEFORE INSERT ON entries \
                 BEGIN SELECT RAISE(ABORT, 'injected'); END;",
            )
            .unwrap();

        let refreshed = tokio::task::spawn_blocking(move || {
            let cli = update_test_cli(false);
            let ((cloud, _), output, _) =
                capture_phase_documents(&cli, || sync_project_cloud(&cas_root, false, &cli));
            assert!(output.contains("Pull incomplete"), "{output}");
            let ok = || ProjectPhase::Ok(String::new());
            let results = RefreshResults {
                receipts: vec![ProjectRefreshReceipt {
                    project,
                    unregistered: false,
                    retired_toml: None,
                    migration: ok(),
                    search_index: ok(),
                    skills: ok(),
                    membership: ok(),
                    cloud,
                    details: String::new(),
                    documents: Vec::new(),
                    timings: Default::default(),
                    phase_details: (0..4)
                        .map(|_| (true, String::new()))
                        .chain([(false, output)])
                        .collect(),
                }],
                user_level: ok(),
                user_details: String::new(),
                user_documents: Vec::new(),
                user_retired_toml: Vec::new(),
                skipped_unregistered: Vec::new(),
                daemon_outcomes: Vec::new(),
                sweep_timing: Default::default(),
            };
            let started = std::time::Instant::now();
            let args = update_test_args();
            finish_project_refresh(&args, &cli, results, None, None, None, started)
        });
        let error = refreshed.await.unwrap().err().expect("a lost row must fail the refresh");
        let failed = error.downcast_ref::<RefreshFailed>().unwrap();
        let causes: Vec<_> =
            failed.0.sweep.iter().flat_map(|sweep| &sweep.findings).map(|found| &found.cause).collect();
        assert_eq!(causes.len(), 1, "team={team:?}: {causes:?}");
        assert!(causes[0].contains("mem-lost"), "team={team:?}: {causes:?}");
    }
}

#[test]
fn discovery_never_returns_the_user_level_store_as_a_project() {
    let guard = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = guard.home().to_path_buf();
    make_project(&home.join("Workspace"));

    let discovery = discover_local_projects(Some(&home.join(".cas")));

    assert_eq!(user_level_store_root(), Some(home.join(".cas")));
    assert!(
        !discovery.projects.contains(&home),
        "the user-level store must never be counted as a project: {:?}",
        discovery.projects
    );
}

#[test]
fn discovery_does_not_descend_into_cas_internal_directories() {
    let guard = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = guard.home().to_path_buf();
    let project = home.join("Workspace").join("demo");
    make_project(&project);
    let worktree = project.join(".cas").join("worktrees").join("lane-1");
    make_project(&worktree);
    let backup = project.join(".cas").join("backup").join("20260904_000000");
    std::fs::create_dir_all(&backup).expect("create fixture backup");
    std::fs::write(backup.join("cas.db"), b"").expect("create fixture backup store");

    let mut scanned = BTreeSet::new();
    scan_for_projects(&home, MAX_SCAN_DEPTH, &mut scanned);

    assert!(scanned.contains(&project));
    assert!(
        !scanned.contains(&worktree),
        "factory worktrees under .cas/ are not separate projects: {:?}",
        scanned
    );
    assert!(
        !scanned.iter().any(|path| path.starts_with(&backup)),
        "migration backups under .cas/ are not projects: {:?}",
        scanned
    );
}

#[test]
fn discovery_separates_registered_projects_from_scan_only_and_storeless_ones() {
    let guard = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = guard.home().to_path_buf();
    let workspace = home.join("Workspace");
    let with_store = workspace.join("with-store");
    make_project(&with_store);
    let storeless = workspace.join("storeless");
    std::fs::create_dir_all(storeless.join(".cas")).expect("create storeless fixture");
    std::fs::write(
        storeless.join(".cas/config.toml"),
        "[project]\ncanonical_id = \"storeless\"\n",
    )
    .expect("pin scan-only project identity");
    crate::store::known_repos::ensure_host_schema().expect("bootstrap known-repos schema");
    crate::store::known_repos::register_repo_strict(&with_store)
        .expect("register temp-root fixture");

    let discovery = discover_local_projects(None);

    assert!(
        !discovery.projects.contains(&with_store),
        "a temp-root project must not be refreshed by host discovery: {:?}",
        discovery.projects
    );
    assert!(discovery.skipped_unregistered.iter().any(|skip| skip.project == with_store));
    assert!(
        !discovery.unregistered.contains(&with_store),
        "a registered temp-root project must not be relabeled as scan-only: {:?}",
        discovery.unregistered
    );
    assert!(
        discovery
            .skipped_unregistered
            .iter()
            .any(|skip| skip.project == storeless),
        "a scan-only directory with no cas.db must be listed, not silently dropped: {:?}",
        discovery.skipped_unregistered
    );
    assert!(
        !discovery.projects.contains(&storeless),
        "a directory with no store has nothing to migrate: {:?}",
        discovery.projects
    );
}

#[test]
fn schema_status_json_names_the_store_it_migrated() {
    let line = schema_status_json(
        Some(Path::new("/home/alice/projects/demo/.cas")),
        r#""schema_status":"updated","current_version":248"#,
    );

    let parsed: serde_json::Value = serde_json::from_str(&line).expect("schema status is JSON");
    assert_eq!(parsed["store"], "/home/alice/projects/demo/.cas");
    assert_eq!(parsed["schema_status"], "updated");
    assert_eq!(parsed["current_version"], 248);

    let unset = schema_status_json(None, r#""schema_status":"not_initialized""#);
    let parsed: serde_json::Value = serde_json::from_str(&unset).expect("schema status is JSON");
    assert!(parsed["store"].is_null(), "line was: {unset}");
}



#[test]
fn refresh_receipt_names_each_skipped_project_and_why_it_was_not_refreshed() {
    let receipt = project_refresh_receipt_json(
        &[],
        &ProjectPhase::Ok("up to date".to_string()),
        &[SkippedProject {
            project: PathBuf::from("/tmp/container-copy"),
            reason: "its .cas has no [project] canonical_id pin and no git origin remote".to_string(),
        }],
        None,
        None,
    );

    assert_eq!(receipt["skipped_unregistered"][0]["project"], "/tmp/container-copy");
    assert!(receipt["skipped_unregistered"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("no git origin remote"));
}

#[test]
fn register_receipt_says_a_scratch_project_was_not_registered_cas_ad27() {
    use cas_store::KnownRepoStore;

    let guard = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = guard.home().to_path_buf();
    let scratch = home.join("scratch");
    let real = home.join("Workspace/real");
    let throwaway = scratch.join("p1");
    make_project(&real);
    make_project(&throwaway);
    crate::store::known_repos::ensure_host_schema().expect("bootstrap known-repos schema");
    std::fs::write(
        home.join(".cas/config.toml"),
        format!(
            "[factory]\nscratch_root = {:?}\n",
            scratch.display().to_string()
        ),
    )
    .expect("declare the scratch root");

    let registered = register_in_host_registry(&real).expect("register a real project");
    let receipt = registration_receipt(&real, &registered);
    assert_eq!(receipt["registered"], real.to_str().unwrap());

    let skipped = register_in_host_registry(&throwaway).expect("a scratch project is not an error");
    let receipt = registration_receipt(&throwaway, &skipped);
    assert!(receipt["registered"].is_null(), "{receipt}");
    assert_eq!(receipt["scratch_root"], scratch.to_str().unwrap());
    let store = crate::store::known_repos::open_host_known_repo_store().expect("open registry");
    assert_eq!(store.count().expect("count rows"), 1);
}

#[test]
fn register_flag_parses_and_targets_a_project_path() {
    let parsed = crate::cli::try_parse_from_with_wordmark([
        "cas",
        "update",
        "--register",
        "/home/alice/projects/demo",
    ])
    .expect("--register must parse");

    let Some(crate::cli::Commands::Update(args)) = parsed.command else {
        panic!("expected update command");
    };
    assert_eq!(
        args.register.as_deref(),
        Some(Path::new("/home/alice/projects/demo"))
    );
}

/// cas-4df0: `cas update --check` leads with the verdict, then two rows, then
/// at most one remedy; the plain render fits 80 columns.
#[test]
fn check_report_leads_with_the_verdict_and_names_one_remedy() {
    let clean = render_plain_at(80, |fmt| {
        render_check_report(
            fmt,
            &CheckView {
                current_version: "3.17.2",
                latest_version: "3.17.2",
                binary_update_available: false,
                schema: Some((254, 254, 0)),
            },
        )
    });
    assert!(
        clean.starts_with("[OK] up to date · Cassy 3.17.2 · schema v254\n"),
        "{clean}"
    );
    assert!(clean.contains("Binary    3.17.2 installed · 3.17.2 latest"), "{clean}");
    assert!(clean.contains("Schema    v254 applied · v254 latest"), "{clean}");
    assert!(!clean.contains("→"), "nothing to do, no remedy: {clean}");

    let pending = render_plain_at(80, |fmt| {
        render_check_report(
            fmt,
            &CheckView {
                current_version: "3.17.2",
                latest_version: "9.99.7",
                binary_update_available: true,
                schema: Some((254, 256, 2)),
            },
        )
    });
    assert!(
        pending.starts_with(
            "[WARN] update available · 3.17.2 → 9.99.7 · 2 migrations pending\n"
        ),
        "{pending}"
    );
    assert!(pending.contains("  → cas update\n"), "{pending}");
    assert!(pending.contains("cas update --dry-run previews the 2 pending"), "{pending}");

    let uninitialized = render_plain_at(80, |fmt| {
        render_check_report(
            fmt,
            &CheckView {
                current_version: "3.17.2",
                latest_version: "3.17.2",
                binary_update_available: false,
                schema: None,
            },
        )
    });
    assert!(uninitialized.contains("no Cassy store in this directory"), "{uninitialized}");
    for line in clean.lines().chain(pending.lines()).chain(uninitialized.lines()) {
        assert!(line.chars().count() <= 80, "overflow: {line:?}");
    }
}

/// cas-4df0 / cas-0aa5: the sweep's phase line names converged and failed
/// projects, and its receipt keeps the count grammar scripts grep for.
#[test]
fn refresh_phase_result_counts_projects_and_receipt_keeps_count_grammar() {
    let clean = refresh_phase_result(&Ok(RefreshReport {
        project_count: 2,
        elapsed: std::time::Duration::from_millis(1200),
        ..Default::default()
    }));
    assert_eq!(clean.verdict, Verdict::Ok);
    let report = RefreshReport {
        project_count: 12,
        failed_count: 3,
        failed_projects: 2,
        user_level_failed: true,
        warned_count: 1,
        skipped_unregistered: 1,
        elapsed: std::time::Duration::from_secs(4),
        ..Default::default()
    };
    let lines = receipt_lines(&report, 78);
    assert!(!lines.is_empty());
    assert!(lines.iter().all(|line| line.chars().count() <= 78));
    let failed = refresh_phase_result(&Err(RefreshFailed(report).into()));
    assert_eq!(failed.verdict, Verdict::Error);
}

/// cas-0aa5: the operator's 3.62 `cas update -y` transcript, replayed from
/// its reconstructed fixture through the real phases and renderer. The
/// binary verdict and the refresh verdict are the first two results; each
/// failure is one finding with one remedy; raw phase output stays out.
#[cfg(unix)]
#[test]
fn partial_refresh_transcript_leads_with_binary_then_refresh_verdict_cas_0aa5() {
    let _output_lock = update_output_lock();
    let mut fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../docs/design/cli/fixtures/cas-update-partial-refresh.json"
    )))
    .unwrap();
    fixture["refresh_ms"] = 0.into();
    fixture["binary"]["elapsed_ms"] = 0.into();
    fixture["binary"]["current"] = "9.99.1".into();
    fixture["binary"]["latest"] = "9.99.1".into();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.json");
    std::fs::write(&path, fixture.to_string()).unwrap();
    let mut args = update_test_args();
    args.version = None;
    args.yes = true;
    // As `--render-fixture` does: a replay never reexecs the host's live factory daemons.
    args.render_fixture = Some(path.clone());

    let (result, output) = capture_phase(true, || {
        crate::cli::update::fixture::render(&path, &args, &update_test_cli(false))
    });

    result.expect_err("a partial refresh must still exit nonzero");
    // The binary phase's verdict leads, then the refresh phase's.
    let verdicts = output
        .lines()
        .filter_map(|line| line.strip_prefix('[')?.split(']').next())
        .collect::<Vec<_>>();
    assert_eq!(verdicts.get(..2), Some(&["OK", "ERROR"][..]), "{output}");
    assert!(output.lines().all(|line| line.chars().count() <= 80), "{output}");
}

#[test]
fn cloud_findings_keep_c_locale_cause_and_remedy_cas_2c9c() {
    for (summary, cause, remedy) in [
        (
            "[WARN] Push incomplete - 1 rejected by cloud (invalid_json_nul x1) - invalid_json_nul: Follow https://github.com/Richards-LLC/petra-stella-cloud/issues/184, then `cas cloud queue --retry --retry-reason invalid_json_nul` - queued rows remain - run cas cloud queue --retry\n",
            "push incomplete: 1 rejected by cloud (invalid_json_nul x1)",
            "Follow https://github.com/Richards-LLC/petra-stella-cloud/issues/184, then `cas cloud queue --retry --retry-reason invalid_json_nul`",
        ),
        (
            "[WARN] Pull incomplete - 1 errors - run cas cloud pull\n",
            "pull incomplete: 1 errors",
            "cas cloud pull",
        ),
    ] {
        assert_eq!(
            findings::cause_and_remedy("cloud sync: counts only", summary),
            (cause.to_owned(), Some(remedy.to_owned())),
            "lost cloud finding from {summary:?}"
        );
    }
}

#[test]
fn store_schema_gate_names_a_failed_migration_cas_91a3() {
    let temp = tempfile::TempDir::new().unwrap();
    let failed = ProjectPhase::Failed("migration: database is locked".to_string());
    assert_eq!(
        store_schema_gate(temp.path(), &failed).as_deref(),
        Some("schema not current: the migration phase failed (see migr)")
    );
    // No store at all: nothing to read stale, nothing to gate.
    assert_eq!(
        store_schema_gate(temp.path(), &ProjectPhase::Ok("migration".into())),
        None
    );
}

/// cas-49c0: a factory worker's `cas update` refreshes only its own worktree.
#[test]
fn worker_update_is_scoped_to_its_own_worktree_cas_49c0() {
    use super::{UpdateMode, WorkerUpdatePlan, worker_update_plan};
    let worktree = std::path::Path::new("/repo/.cas/worktrees/quick-bear-33");
    assert_eq!(
        worker_update_plan(Some("worker"), Some(worktree), UpdateMode::Sync),
        WorkerUpdatePlan::SyncWorktree(worktree.to_path_buf()),
        "a worker's --sync writes its own worktree, not the main checkout"
    );
    for mode in [UpdateMode::AllProjects, UpdateMode::Register, UpdateMode::User, UpdateMode::Full, UpdateMode::SchemaOnly, UpdateMode::Refresh] {
        match worker_update_plan(Some("worker"), Some(worktree), mode) {
            WorkerUpdatePlan::Refuse(message) => assert!(
                message.contains("cas update --sync") && message.contains(&worktree.display().to_string()),
                "{mode:?}: {message}"
            ),
            other => panic!("{mode:?} must be refused for a worker: {other:?}"),
        }
    }
    // Read-only and post-swap runs stay available.
    for mode in [UpdateMode::Check, UpdateMode::PostSwap] {
        assert_eq!(worker_update_plan(Some("worker"), Some(worktree), mode), WorkerUpdatePlan::Unrestricted);
    }
    // A worker with no bound worktree cannot be scoped: refuse --sync too.
    assert!(matches!(
        worker_update_plan(Some("worker"), None, UpdateMode::Sync),
        WorkerUpdatePlan::Refuse(_)
    ));
    // The supervisor and an operator shell are unaffected.
    for role in [None, Some("supervisor"), Some("")] {
        for mode in [UpdateMode::Sync, UpdateMode::AllProjects, UpdateMode::Full] {
            assert_eq!(worker_update_plan(role, Some(worktree), mode), WorkerUpdatePlan::Unrestricted);
        }
    }
}

/// cas-8030: in the compact `cas update` view, a project whose only non-✓
/// phases are skipped ("not cloud-linked") prints its table row and no
/// details block; a project with a warned phase keeps its details. Every line
/// fits 80 columns. `verbose` still prints every project's details.
#[test]
fn skipped_phases_print_no_details_block_snapshot_cas_8030() {
    let unlinked = ProjectRefreshReceipt {
        project: PathBuf::from("/home/alice/projects/notes"),
        unregistered: false,
        retired_toml: None,
        migration: ProjectPhase::Ok("v248".to_owned()),
        search_index: ProjectPhase::Ok("up to date".to_owned()),
        skills: ProjectPhase::Ok("up to date".to_owned()),
        membership: ProjectPhase::Skipped("not cloud-linked".to_owned()),
        cloud: ProjectPhase::Skipped("not cloud-linked".to_owned()),
        details: String::new(),
        documents: Vec::new(),
        timings: Default::default(),
        phase_details: vec![
            (true, "[OK] Migrations current".to_owned()),
            (false, "[SKIP] membership: not cloud-linked".to_owned()),
            (false, "[SKIP] cloud: not cloud-linked".to_owned()),
        ],
    };
    let warned = ProjectRefreshReceipt {
        project: PathBuf::from("/home/alice/projects/demo"),
        unregistered: false,
        retired_toml: None,
        migration: ProjectPhase::Ok("v248".to_owned()),
        search_index: ProjectPhase::Warning("index busy".to_owned()),
        skills: ProjectPhase::Ok("up to date".to_owned()),
        membership: ProjectPhase::Ok("2 memberships".to_owned()),
        cloud: ProjectPhase::Ok("synced".to_owned()),
        details: String::new(),
        documents: Vec::new(),
        timings: Default::default(),
        phase_details: vec![
            (true, "[OK] Migrations current".to_owned()),
            (false, "[WARN] search index: index busy, retry later".to_owned()),
        ],
    };
    let receipts = vec![unlinked, warned];
    let user_level = ProjectPhase::Ok("current".to_owned());

    let compact = render_project_refresh_summary(&receipts, &user_level, "", &[], false);
    assert_eq!(
        compact,
        "  project         migr  index  skills  member  cloud  note            \n  projects/notes  ✓     ✓      ✓       –       –      not cloud-linked\n  projects/demo   ✓     ⚠      ✓       ✓       ✓      index busy      \n  projects/demo details:\n    [WARN] search index: index busy, retry later\n  [OK] user-level store: current\n",
        "compact output was:\n{compact}"
    );
    assert!(
        compact.lines().all(|line| line.chars().count() <= 80),
        "every line fits 80 columns:\n{compact}"
    );

    let verbose = render_project_refresh_summary(&receipts, &user_level, "", &[], true);
    assert!(
        verbose.contains("notes details:") && verbose.contains("demo details:"),
        "verbose prints every project's details:\n{verbose}"
    );
}

/// cas-937a: cas-8030 kept skipped phases table-only, and briefly took a dry
/// run's planned phases with them. The compact view then never said "DRY RUN"
/// (integration `update_all_projects_test.rs:88` failed on the epic). A planned
/// phase keeps its details block; a skipped one still gets none.
#[test]
fn dry_run_planned_phases_keep_their_details_block_cas_937a() {
    let planned = ProjectRefreshReceipt {
        project: PathBuf::from("/home/alice/projects/first"),
        unregistered: false,
        retired_toml: None,
        migration: ProjectPhase::Planned("would apply 2 migrations".to_owned()),
        search_index: ProjectPhase::Skipped("dry run".to_owned()),
        skills: ProjectPhase::Skipped("dry run".to_owned()),
        membership: ProjectPhase::Skipped("dry run".to_owned()),
        cloud: ProjectPhase::Skipped("dry run".to_owned()),
        details: String::new(),
        documents: Vec::new(),
        timings: Default::default(),
        phase_details: vec![(
            false,
            "[DRY RUN] migration: would apply 2 migrations\n".to_owned(),
        )],
    };
    let compact = render_project_refresh_summary(
        &[planned],
        &ProjectPhase::Planned("migrate and sync builtins".to_owned()),
        "",
        &[],
        false,
    );
    assert!(
        compact.contains("  projects/first details:\n    [DRY RUN] migration: would apply 2 migrations"),
        "a dry run says so in the compact view:\n{compact}"
    );
}

/// cas-4585: exercise the native update sweep with physical cwd, HOME and
/// registry confined to the fixture. Git, SQLite and managed-file refresh
/// remain real; only the unrelated user builtin/network phase is inert.
#[test]
fn cas_4585_native_update_retires_config_preserving_values_comments_and_noop() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    // Host-wide discovery excludes /tmp, so use its existing sanctioned
    // fixture parent rather than weakening project eligibility.
    let fixture_home = tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
    let home = fixture_home.path().canonicalize().unwrap();
    env.set("CODEX_HOME", env.home().join(".codex"));
    env.set("CAS_TEST_CODEX_CONFIG_ROOT", &home);
    env.set("HOME", &home);
    env.set_current_dir(&home);
    env.set("XDG_CONFIG_HOME", home.join(".config"));
    env.remove("CAS_AGENT_ROLE");
    env.remove("CAS_SKIP_FACTORY_TOOLING");
    let projects = home.join("projects");
    let project = cas_6718_drifted_project(&projects);
    let root = project.join(".cas");
    let host = crate::store::init_cas_dir(&home).unwrap();
    let global = crate::config::global_cas_dir().unwrap();
    std::fs::create_dir_all(&global).unwrap();
    env.set("CAS_ROOT", &root);
    env.set_current_dir(&project);
    env.set("CAS_PROJECT_ROOTS", &projects);
    let legacy = concat!(
        "# operator introduction\n",
        "[factory] # factory header\n",
        "# preserve retirement rationale\n",
        "merge_sweep = true # preserve inline note\n",
        "merge_sweep_timeout_secs = 17\n",
        "strict_cli = false # active explicit override\n",
        "future_policy = 'keep me'\n",
        "[factory.merge_sweep_env] # former environment\n",
        "TOKEN = 'fixture-only-token'\n",
        "[code_review]\nowner = 'worker'\nfuture_owner = 'keep this too'\n",
        "[notifications] # retired pop-up\nsound_enabled = true\n",
        "[project]\ncanonical_id = 'retirement-fixture'\n",
        // Explicit stages opt out of the upkeep adoption window (covered by
        // the native sweep test), so only retirement changes this config.
        "[upkeep]\ncodemap = 'enforce'\nproduct_overview = 'enforce'\n",
        "[qa.registry]\nenforce = 'enforce'\n",
    );
    for dir in [&root, &host, &global] {
        std::fs::write(dir.join("config.toml"), legacy).unwrap();
    }
    let before: crate::config::Config = toml::from_str(legacy).unwrap();
    let mut args = update_test_args();
    args.all_projects = true;
    args.refresh_receipt = Some(home.join("refresh.json"));
    let cli = update_test_cli(false);
    let run = || {
        let (result, output) = capture_phase(true, || {
            let startup =
                crate::cli::try_parse_from_with_wordmark(["cas", "update", "--all-projects"])
                    .unwrap();
            let _notices = crate::cli::startup_config_notices(&startup);
            // The real binary first reads config to decide crash-reporting
            // policy, then startup logging, then project discovery.
            let _enabled = crate::sentry::is_sentry_enabled();
            crate::config::Config::load(&root).unwrap();
            refresh_all_projects_with_user_refresh(
                &args,
                &cli,
                Some(&root),
                None,
                None,
                None,
                || refresh_user_level_store_with_builtins(&args, &cli, || Ok(())),
            )
        });
        #[cfg(unix)]
        assert!(
            !output.contains("ignored and dropped on the next save"),
            "raw startup notice escaped structured maintenance: {output}"
        );
        result
    };
    let report = run().unwrap();
    let sweep = report.sweep.as_ref().unwrap();
    assert_eq!(sweep.config.repaired, 3);
    assert_eq!(sweep.config.entries_removed, 15);
    let rendered = render_plain_at(80, |fmt| findings::print(fmt, sweep).map(|_| ()));

    let receipt = read_refresh_receipt(args.refresh_receipt.as_ref().unwrap()).unwrap();
    assert_eq!(receipt["projects"].as_array().unwrap().len(), 1);
    for dir in [&root, &host, &global] {
        let raw = std::fs::read_to_string(dir.join("config.toml")).unwrap();
        let parsed: toml::Value = toml::from_str(&raw).unwrap();
        assert!(parsed["factory"].get("merge_sweep").is_none(), "update must retire the ignored sweep key");
        assert!(parsed["factory"].get("merge_sweep_env").is_none());
        assert!(parsed["notifications"].get("sound_enabled").is_none());
        assert!(parsed["code_review"].get("owner").is_none());
        assert_eq!(parsed["code_review"]["future_owner"].as_str(), Some("keep this too"));
        for comment in ["operator introduction", "factory header", "retirement rationale", "inline note", "active explicit override", "former environment", "retired pop-up"] {
            assert!(raw.contains(comment), "lost operator comment {comment}");
        }
        let after: crate::config::Config = toml::from_str(&raw).unwrap();
        assert_eq!(serde_json::to_value(&before).unwrap(), serde_json::to_value(after).unwrap());
    }
    let backup = receipt["projects"][0]["retired_toml"]["backup"].as_str().unwrap();
    assert_eq!(std::fs::read_to_string(backup).unwrap(), legacy);
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(backup).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let original = std::fs::metadata(root.join("config.toml"))
        .unwrap()
        .modified()
        .unwrap();
    // Current read-only configs need no write eligibility, including during
    // a real native repeat across project, host and global stores.
    for dir in [&root, &host, &global] {
        let path = dir.join("config.toml");
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions).unwrap();
    }
    let repeat = run().unwrap();
    assert_eq!(repeat.sweep.as_ref().unwrap().config.repaired, 0);
    assert_eq!(
        std::fs::metadata(root.join("config.toml"))
            .unwrap()
            .modified()
            .unwrap(),
        original
    );
    let receipt = read_refresh_receipt(args.refresh_receipt.as_ref().unwrap()).unwrap();
    assert_eq!(
        receipt["projects"][0]["retired_toml"]["status"],
        "unchanged"
    );
    assert!(!project.join(".cas/.cas").exists());

    // Planning a retired read-only config must also leave it untouched and
    // create neither a config lock nor a before-copy directory.
    let preview = home.join("readonly-preview");
    std::fs::create_dir(&preview).unwrap();
    let path = preview.join("config.toml");
    std::fs::write(&path, legacy).unwrap();
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions).unwrap();
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(crate::config::retire_config(&preview, true).status, "planned");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), legacy);
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), modified);
    assert_eq!(std::fs::read_dir(&preview).unwrap().count(), 1);
}

#[test]
#[cfg(unix)]
fn cas_4585_retired_notices_survive_nested_failure_and_other_modes() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    env.set_current_dir(&home);
    let root = home.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    env.set("CAS_ROOT", &root);
    let path = root.join("config.toml");
    let original = "[factory]\nmerge_sweep = true\n[notifications]\nsound_enabled = true\n";
    std::fs::write(&path, original).unwrap();
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions).unwrap();
    let startup =
        crate::cli::try_parse_from_with_wordmark(["cas", "update", "--all-projects"]).unwrap();
    let projection = tempfile::tempdir().unwrap();
    std::fs::create_dir(projection.path().join(".cas")).unwrap();
    std::fs::write(projection.path().join(".cas/config.toml"), original).unwrap();
    let (_, output) = capture_phase(true, || {
        let _outer = crate::cli::startup_config_notices(&startup);
        let _enabled = crate::sentry::is_sentry_enabled();
        let (_, nested) = capture_phase(true, || {
            let _inner = crate::cli::startup_config_notices(&startup);
            crate::config::Config::load(&root).unwrap();
        });
        assert!(
            nested.is_empty(),
            "nested scope drained its caller's notices: {nested}"
        );
        // The real index-side hook projection must attribute its copied
        // config to the owning project, never a disposable temp directory.
        crate::cli::hook::configure_claude_hooks_for_index(projection.path(), &home, &root).unwrap();
        assert_eq!(crate::config::retire_config(&root, false).status, "failed");
        // A refused or failed maintenance does not resolve this file. Scope
        // exit replays it even if the command never reaches a final receipt.
    });
    assert!(
        output
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains("retired config settings remain ignored"),
        "{output}"
    );
    assert!(
        !output.contains(&projection.path().display().to_string()),
        "temporary projection became an operator finding: {output}"
    );
    assert!(!output.contains("ignored and dropped on the next save"));
    assert!(
        output.lines().all(|line| line.chars().count() <= 80),
        "{output}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    // --check is not native maintenance: its ordinary config diagnostic is
    // neither hidden nor consumed by the earlier updater scope.
    let check = crate::cli::try_parse_from_with_wordmark(["cas", "update", "--check"]).unwrap();
    let (_, ordinary) = capture_phase(true, || {
        let _scope = crate::cli::startup_config_notices(&check);
        crate::config::Config::load(&root).unwrap();
    });
    assert!(
        ordinary.contains("ignored and dropped on the next save"),
        "{ordinary}"
    );
}

#[test]
fn cas_4585_native_update_keeps_bad_configs_and_other_phase_remedies() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let fixture_home = tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
    let home = fixture_home.path().canonicalize().unwrap();
    env.set("CODEX_HOME", env.home().join(".codex"));
    env.set("CAS_TEST_CODEX_CONFIG_ROOT", &home);
    env.set("HOME", &home);
    env.set_current_dir(&home);
    env.set("XDG_CONFIG_HOME", home.join(".config"));
    env.remove("CAS_AGENT_ROLE");
    env.remove("CAS_SKIP_FACTORY_TOOLING");
    let projects = home.join("projects");
    let healthy = cas_6718_drifted_project(&projects.join("healthy"));
    let broken = cas_6718_drifted_project(&projects.join("broken"));
    let readonly = cas_6718_drifted_project(&projects.join("readonly"));
    let host = crate::store::init_cas_dir(&home).unwrap();
    let global = crate::config::global_cas_dir().unwrap();
    std::fs::create_dir_all(&global).unwrap();
    let retired = "[factory]\nmerge_sweep = true\n[notifications]\nsound_enabled = true\n[code_review]\nowner = 'worker'\n";
    std::fs::write(global.join("config.toml"), retired).unwrap();
    let readonly_config = readonly.join(".cas/config.toml");
    std::fs::write(&readonly_config, retired).unwrap();
    let mut permissions = std::fs::metadata(&readonly_config).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&readonly_config, permissions).unwrap();
    let root = healthy.join(".cas");
    env.set("CAS_ROOT", &root);
    env.set_current_dir(&healthy);
    env.set("CAS_PROJECT_ROOTS", &projects);
    let invalid = "[factory\nmerge_sweep = true\n";
    for directory in [&host, &broken.join(".cas")] {
        std::fs::write(directory.join("config.toml"), invalid).unwrap();
    }
    #[cfg(unix)]
    {
        // Ambiguous ownership is an inaccessible cleanup target even though
        // an ordinary config reader can follow it. Never replace its link.
        let linked = broken.join(".cas/config.toml");
        std::fs::remove_file(&linked).unwrap();
        std::os::unix::fs::symlink(host.join("config.toml"), linked).unwrap();
    }
    std::fs::write(
        root.join("config.toml"),
        "[factory]\nmerge_sweep = true\nstrict_cli = false\n",
    )
    .unwrap();
    let mut args = update_test_args();
    args.all_projects = true;
    args.refresh_receipt = Some(home.join("refresh.json"));
    let (result, output) = capture_phase(true, || {
        refresh_all_projects_with_user_refresh(
            &args,
            &update_test_cli(false),
            Some(&root),
            None,
            None,
            None,
            || ProjectPhase::Failed("builtin repair failed; run `cas update --user`".into()),
        )
    });
    assert!(result.is_err());
    let report = refresh_report(&result).unwrap();
    assert_eq!(report.failed_projects, 2);
    assert!(report.user_level_failed);
    let sweep = report.sweep.as_ref().unwrap();
    assert_eq!(sweep.config.repaired, 2);
    assert_eq!(sweep.config.failed, 3);
    let rendered = render_plain_at(80, |fmt| findings::print(fmt, sweep).map(|_| ()));
    assert!(rendered.contains("builtin repair failed"));

    // Longer phase remedies can wrap this cause between words at 80 columns.
    let prose = rendered.split_whitespace().collect::<Vec<_>>().join(" ");

    assert!(rendered.lines().all(|line| line.chars().count() <= 80), "{rendered}");
    assert!(
        rendered.contains("cas update --user"),
        "existing phase remedy lost: {rendered}"
    );

    let receipt = read_refresh_receipt(args.refresh_receipt.as_ref().unwrap()).unwrap();
    assert_eq!(receipt["config_maintenance"]["failed"], 3);
    assert_eq!(receipt["config_maintenance"]["repaired"], 2);
    let _ = receipt["user_builtins"]
            .as_str()
            .unwrap();
    assert_eq!(std::fs::read_to_string(&readonly_config).unwrap(), retired);
    for directory in [&host, &broken.join(".cas")] {
        assert_eq!(
            std::fs::read_to_string(directory.join("config.toml")).unwrap(),
            invalid
        );
        assert!(!directory.join("config-retirement-backups").exists());
    }
    #[cfg(unix)]
    assert!(
        std::fs::symlink_metadata(broken.join(".cas/config.toml"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        !std::fs::read_to_string(root.join("config.toml"))
            .unwrap()
            .contains("merge_sweep")
    );
}

/// Different valid TOML spellings must retire the same ignored values without
/// treating a '#' inside a secret as a comment to preserve.
#[test]
fn cas_4585_retirement_preserves_dotted_inline_and_multiline_config() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    assert_eq!(
        crate::config::retire_config(directory.path(), false).status,
        "missing"
    );
    std::fs::write(&path, "[factory]\nstrict_cli = false\n").unwrap();
    assert_eq!(
        crate::config::retire_config(directory.path(), false).status,
        "unchanged"
    );
    assert_eq!(
        std::fs::read_dir(directory.path()).unwrap().count(),
        1,
        "a current config must not create locks or backups"
    );
    for raw in [
        "factory.merge_sweep = [\n 'fixture#secret', # keep array comment\n]\nfactory.merge_sweep_timeout_secs = 17\nfactory.strict_cli = false # keep active comment\ncode_review.owner = 'worker'\ncode_review.future_owner = '#keep'\nnotifications.enabled = false\nnotifications.tasks.endpoint = 'fixture#secret'\n",
        "factory = { strict_cli = false, merge_sweep = true, future_policy = 'keep', merge_sweep_env = { TOKEN = 'fixture#secret' }, merge_sweep_timeout_secs = 17 } # keep active comment\ncode_review = { owner = 'worker', future_owner = '#keep' }\nnotifications = { enabled = false, tasks = { endpoint = 'fixture#secret' } } # keep retired comment\n",
    ] {
        std::fs::write(&path, raw).unwrap();
        let before: crate::config::Config = toml::from_str(raw).unwrap();
        let plan = crate::config::retire_config(directory.path(), true);
        assert_eq!(plan.status, "planned", "{plan:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        let receipt = crate::config::retire_config(directory.path(), false);
        assert_eq!(receipt.status, "repaired", "{receipt:?}");
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(
            !after.contains("fixture#secret"),
            "retired string leaked into preserved comments"
        );
        for comment in raw
            .lines()
            .filter_map(|line| line.find("# keep").map(|at| &line[at..]))
        {
            assert!(after.contains(comment), "lost {comment}");
        }
        let current: crate::config::Config = toml::from_str(&after).unwrap();
        assert_eq!(
            serde_json::to_value(before).unwrap(),
            serde_json::to_value(current).unwrap()
        );
        let doc: toml::Value = toml::from_str(&after).unwrap();
        assert_eq!(doc["code_review"]["future_owner"].as_str(), Some("#keep"));
        assert_eq!(
            crate::config::retire_config(directory.path(), false).status,
            "unchanged"
        );
    }
}
