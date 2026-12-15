use crate::cli::update::execute;

use super::*;

#[test]
fn test_is_newer() {
    assert!(is_newer("0.3.0", "0.2.0"));
    assert!(is_newer("0.2.1", "0.2.0"));
    assert!(is_newer("1.0.0", "0.9.9"));
    assert!(!is_newer("0.2.0", "0.2.0"));
    assert!(!is_newer("0.1.0", "0.2.0"));
    assert!(is_newer("v0.3.0", "0.2.0"));
    assert!(is_newer("0.3.0", "v0.2.0"));
}

#[test]
fn post_swap_command_targets_install_destination_path() {
    let install_destination = Path::new("/usr/local/bin/cas");
    let command = build_post_swap_command(install_destination, "3.7.7", true);

    assert_eq!(command.get_program(), "/usr/local/bin/cas");
    let args: Vec<_> = command.get_args().collect();
    assert_eq!(args, ["update", "--post-swap", "--from", "3.7.7", "--json"]);

    // The installed child must inherit the caller's --verbose (cas-c738).
    let command = build_post_swap_command_with_receipt(
        install_destination,
        "3.7.7",
        false,
        true,
        Some(Path::new("/tmp/receipt")),
    );
    let args: Vec<_> = command.get_args().collect();
    assert!(args.contains(&std::ffi::OsStr::new("--verbose")));
}

#[test]
fn strip_deleted_suffix_from_linux_process_path() {
    assert_eq!(
        strip_deleted_suffix(PathBuf::from("/usr/local/bin/cas (deleted)")),
        PathBuf::from("/usr/local/bin/cas")
    );
    assert_eq!(
        strip_deleted_suffix(PathBuf::from("/usr/local/bin/cas")),
        PathBuf::from("/usr/local/bin/cas")
    );
}


#[test]
fn post_swap_flags_parse_as_a_hidden_terminal_mode() {
    let parsed = crate::cli::try_parse_from_with_wordmark([
        "cas",
        "update",
        "--post-swap",
        "--from",
        "3.7.7",
    ])
    .expect("post-swap flags must parse");

    let Some(crate::cli::Commands::Update(args)) = parsed.command else {
        panic!("expected update command");
    };
    assert!(args.post_swap);
    assert_eq!(args.from.as_deref(), Some("3.7.7"));
}

#[test]
fn post_swap_mode_is_a_terminal_update_path() {
    let _guard = crate::test_env_guard::TestEnvGuard::temp_home();
    let args = UpdateArgs {
        check: false,
        version: None,
        yes: false,
        schema_only: false,
        sync: false,
        user: false,
        dry_run: false,
        keep_backup: false,
        all_projects: false,
        register: None,
        post_swap: true,
        from: Some("3.7.7".to_owned()),
        refresh_receipt: None,
        render_fixture: None,
        refresh_project: None,
        project_receipt: None,
    };
    let cli = Cli {
        json: true,
        full: false,
        verbose: false,
        command: None,
    };

    execute(&args, &cli, None).expect("post-swap mode must not re-enter binary update");
}

// =============================================================================
// cas-91ba: the post-install phases must run on the NEWLY installed binary.
// Installing 3.15.2 from 3.15.1 refreshed with the 3.15.1 image: 16 projects
// instead of 43, no user_level_store, and gabber-studio's ledger wedge still
// reported — a second `cas update` was needed to converge.
// =============================================================================

#[cfg(unix)]
fn write_stub_binary(path: &Path, body: &str) {
    crate::test_paths::warm_stub(path, body);
}

#[cfg(unix)]
#[test]
fn post_swap_refresh_runs_on_the_installed_binary_and_reports_its_version() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp_dir = tempfile::tempdir().expect("create post-swap test directory");
    let installed_binary = temp_dir.path().join("cas-new");
    let root = installed_binary.with_extension("root");
    std::fs::create_dir(&root).unwrap();
    env.set("CAS_ROOT", &root);
    env.set_current_dir(temp_dir.path());
    std::fs::write(root.join("config.toml"), "[factory]\nmerge_sweep = true\n").unwrap();
    std::fs::write(installed_binary.with_extension("receipt"), serde_json::json!({
        "refresh_binary_version": "9.9.9-stub", "projects": [{
            "store": root, "retired_toml": {
                "path": root.join("config.toml"), "status": "repaired", "removed": ["factory.merge_sweep"]
            }
        }], "user_level_store": {"status":"ok"}, "skipped_unregistered": []
    }).to_string()).unwrap();
    // The stub stands in for the freshly installed binary: it records its argv
    // and replaces its fixture config before returning a maintenance receipt.
    write_stub_binary(
        &installed_binary,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.args\"\n\
         printf '[factory]\\n' > \"$0.root/config.toml\"\ncat \"$0.receipt\"\n",
    );

    let (receipt, output) = capture_phase(true, || {
        let cli = crate::cli::try_parse_from_with_wordmark(["cas", "update", "--yes"]).unwrap();
        let _parent_notices = crate::cli::startup_config_notices(&cli);
        crate::config::Config::load(&root).unwrap();
        run_post_swap_refresh(&installed_binary, "3.15.1", "9.9.9-stub", true, false)
            .expect("the post-swap refresh must run the installed binary")
    });
    assert!(
        !output.contains("retired config entries remain ignored"),
        "parent replayed an entry repaired by its verified child: {output}"
    );

    assert_eq!(
        receipt["refresh_binary_version"], "9.9.9-stub",
        "the receipt must name the binary that actually refreshed: {receipt}"
    );
    let args = std::fs::read_to_string(installed_binary.with_extension("args"))
        .expect("stub binary should have recorded its arguments");
    assert!(args.contains("--post-swap"), "{args}");
    assert!(args.contains("3.15.1"), "{args}");
    assert!(args.contains("--json"), "{args}");

    // cas-be05: a child from before the one-document receipt prints each
    // phase's document first; the parent still takes the refresh receipt.
    let old_child = temp_dir.path().join("cas-old");
    write_stub_binary(
        &old_child,
        "#!/bin/sh\n\
         printf '%s\\n' '{\"store\":\"/x/.cas\",\"schema_status\":\"current\"}'\n\
         printf '%s\\n' '{\"refresh_binary_version\":\"9.9.8-old\",\"projects\":[],\"skipped_unregistered\":[]}'\n",
    );
    let receipt = run_post_swap_refresh(&old_child, "3.15.1", "9.9.8-old", true, false)
        .expect("a multi-document child still yields its refresh receipt");
    assert_eq!(receipt["refresh_binary_version"], "9.9.8-old", "{receipt}");
}

#[cfg(unix)]
#[test]
fn post_swap_refresh_failure_tells_the_operator_to_run_update_again() {
    let temp_dir = tempfile::tempdir().expect("create post-swap test directory");
    let missing = temp_dir.path().join("cas-not-installed");

    let error = run_post_swap_refresh(&missing, "3.15.1", "3.15.2", true, false)
        .expect_err("an unusable installed binary must not read as a successful refresh");
    let message = format!("{error:#}");
    assert!(
        message.contains("cas update"),
        "the operator must be told to run cas update again: {message}"
    );
}

#[cfg(unix)]
#[test]
fn post_swap_refresh_spawn_failure_has_a_distinct_receipt_status() {
    let temp_dir = tempfile::tempdir().expect("create post-swap test directory");
    let missing = temp_dir.path().join("cas-not-installed");

    let error = run_post_swap_refresh(&missing, "3.15.1", "3.15.2", true, false)
        .expect_err("an unusable installed binary must remain an error");
    let failure = error
        .downcast_ref::<PostSwapRefreshFailure>()
        .expect("spawn failure should carry a typed failure receipt");
    let receipt = failure
        .receipt
        .as_ref()
        .expect("spawn failure should carry a receipt");

    assert_eq!(receipt["refresh_status"], "spawn_failed");
    assert!(receipt["refresh_binary_version"].is_null(), "{receipt}");
    assert!(
        failure.to_string().contains("could not start")
            && failure.to_string().contains("cas update"),
        "spawn guidance must describe the unavailable child: {failure}"
    );
}

#[cfg(unix)]
#[test]
fn post_swap_refresh_failure_preserves_the_child_receipt_and_failed_project() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp_dir = tempfile::tempdir().expect("create post-swap test directory");
    let root = temp_dir.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    let original = "[factory]\nmerge_sweep = true\n";
    std::fs::write(root.join("config.toml"), original).unwrap();
    env.set("CAS_ROOT", &root);
    env.set_current_dir(temp_dir.path());
    let installed_binary = temp_dir.path().join("cas-failed-refresh");
    std::fs::write(installed_binary.with_extension("receipt"), serde_json::to_vec(&serde_json::json!({
        "refresh_binary_version": "9.9.9-stub",
        "projects": [{"project": "/tmp/failed-project", "cloud_sync": "FAILED: cloud sync: registration missing"}],
        "user_level_store": {"status": "FAILED: config is read-only; run cas update", "retired_toml": [{
            "path": root.join("config.toml"), "status": "failed", "error": "config is read-only"
        }]},
        "skipped_unregistered": []
    })).unwrap()).unwrap();
    write_stub_binary(
        &installed_binary,
        "#!/bin/sh\ncat \"$0.receipt\"\nprintf '%s' 'cloud refresh failed' >&2\nexit 1\n",
    );

    let (result, output) = capture_phase(true, || {
        let cli = crate::cli::try_parse_from_with_wordmark(["cas", "update"]).unwrap();
        let _scope = crate::cli::startup_config_notices(&cli);
        crate::config::Config::load(&root).unwrap();
        run_post_swap_refresh(&installed_binary, "3.15.1", "9.9.9-stub", true, false)
    });
    assert!(
        !output.contains("remain ignored"),
        "failed child receipt was reported twice: {output}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("config.toml")).unwrap(),
        original
    );
    let error = result.expect_err("a failed child refresh must remain an error");
    let failure = error
        .downcast_ref::<PostSwapRefreshFailure>()
        .expect("a child refresh failure should preserve structured failure data");
    let receipt = failure
        .receipt
        .as_ref()
        .expect("the child receipt should be retained");

    assert_eq!(receipt["binary_updated"], true);
    assert_eq!(receipt["version"], "9.9.9-stub");
    assert_eq!(receipt["refresh_binary_version"], "9.9.9-stub");
    assert_eq!(receipt["refresh_status"], "refresh_failed");
    assert_eq!(receipt["projects"][0]["project"], "/tmp/failed-project");
    assert_eq!(
        receipt["projects"][0]["cloud_sync"],
        "FAILED: cloud sync: registration missing"
    );
    assert_eq!(receipt["refresh_stderr"], "cloud refresh failed");
    assert!(
        failure.to_string().contains("refresh ran")
            && failure.to_string().contains("cloud refresh failed"),
        "failure guidance must describe an executed failed refresh: {failure}"
    );
}

#[cfg(unix)]
#[test]
fn plain_post_swap_refresh_failure_preserves_the_child_receipt_and_failed_project() {
    let temp_dir = tempfile::tempdir().expect("create post-swap test directory");
    let installed_binary = temp_dir.path().join("cas-failed-plain-refresh");
    write_stub_binary(
        &installed_binary,
        "#!/bin/sh
receipt=''
while [ \"$#\" -gt 0 ]; do
  if [ \"$1\" = \"--refresh-receipt\" ]; then receipt=\"$2\"; shift 2; else shift; fi
done
printf '%s' '{\"refresh_binary_version\":\"9.9.9-stub\",\"projects\":[{\"project\":\"/tmp/failed-project\",\"cloud_sync\":\"FAILED: cloud sync: project registration missing\"}],\"user_level_store\":{\"status\":\"ok\"}}' > \"$receipt\"
exit 1
",
    );

    let error = run_post_swap_refresh(&installed_binary, "3.15.1", "9.9.9-stub", false, false)
        .expect_err("a failed plain child refresh must preserve its receipt");
    let failure = error
        .downcast_ref::<PostSwapRefreshFailure>()
        .expect("a child refresh failure should preserve structured failure data");
    let receipt = failure
        .receipt
        .as_ref()
        .expect("the child receipt should be retained");

    assert_eq!(receipt["binary_updated"], true);
    assert_eq!(receipt["refresh_binary_version"], "9.9.9-stub");
    assert_eq!(receipt["refresh_status"], "refresh_failed");
    assert_eq!(receipt["projects"][0]["project"], "/tmp/failed-project");
    assert!(
        failure.to_string().contains("/tmp/failed-project")
            && failure.to_string().contains("cas update --all-projects"),
        "plain guidance must name the failed project and remedy: {failure}"
    );
}

#[cfg(unix)]
#[test]
fn post_swap_refresh_failure_without_a_receipt_is_not_reported_as_skipped() {
    let temp_dir = tempfile::tempdir().expect("create post-swap test directory");
    let installed_binary = temp_dir.path().join("cas-no-receipt");
    write_stub_binary(
        &installed_binary,
        "#!/bin/sh\nprintf '%s' 'refresh child failed before producing a receipt' >&2\nexit 1\n",
    );

    let error = run_post_swap_refresh(&installed_binary, "3.15.1", "9.9.9-stub", true, false)
        .expect_err("a child failure without a receipt must remain an error");
    let failure = error
        .downcast_ref::<PostSwapRefreshFailure>()
        .expect("an executed child failure should carry a typed failure receipt");
    let receipt = failure
        .receipt
        .as_ref()
        .expect("an executed child failure should carry a receipt");

    assert_eq!(receipt["refresh_status"], "refresh_failed_no_receipt");
    assert!(
        failure.to_string().contains("post-swap child exited")
            && failure.to_string().contains("refresh child failed"),
        "guidance must distinguish an unreported child from a skipped refresh: {failure}"
    );
    assert_eq!(receipt["message"], failure.to_string());
}

#[test]
fn refresh_receipt_names_the_binary_that_ran_it() {
    let receipt = project_refresh_receipt_json(
        &[],
        &ProjectPhase::Ok(String::new()),
        &[],
        None,
        None,
    );

    assert_eq!(
        receipt["refresh_binary_version"],
        env!("CARGO_PKG_VERSION"),
        "every refresh receipt must name the binary version that produced it: {receipt}"
    );
}

#[test]
fn refresh_receipt_records_partial_failure_before_refresh_returns_error() {
    let temp_dir = tempfile::tempdir().expect("create refresh receipt directory");
    let path = temp_dir.path().join("refresh.json");
    let receipts = vec![ProjectRefreshReceipt {
        project: PathBuf::from("/tmp/failed-project"),
        unregistered: false,
        retired_toml: None,
        migration: ProjectPhase::Ok("migration".to_owned()),
        search_index: ProjectPhase::Ok("no stray root".to_owned()),
        skills: ProjectPhase::Ok("skills".to_owned()),
        membership: ProjectPhase::Ok("membership".to_owned()),
        cloud: ProjectPhase::Failed("cloud sync: project registration missing".to_owned()),
        details: String::new(),
        documents: Vec::new(),
        timings: Default::default(),
        phase_details: Vec::new(),
    }];
    let receipt = project_refresh_receipt_json(
        &receipts,
        &ProjectPhase::Ok("up to date".to_owned()),
        &[],
        None,
        None,
    );

    assert_eq!(receipt["refresh_status"], "refresh_failed");
    write_refresh_receipt(&path, &receipt).expect("partial refresh receipt should be writable");
    let written = read_refresh_receipt(&path).expect("partial refresh receipt should be readable");
    assert_eq!(written["refresh_binary_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(written["projects"][0]["project"], "/tmp/failed-project");
    assert!(
        written["projects"][0]["cloud_sync"]
            .as_str()
            .expect("cloud phase summary")
            .starts_with("FAILED:")
    );
}

#[test]
fn combined_receipt_merges_the_installed_binary_refresh_into_one_document() {
    let refresh = serde_json::json!({
        "refresh_binary_version": "3.15.2",
        "projects": [],
        "user_level_store": {"status": "ok"},
    });

    let combined = combined_update_receipt("3.15.2", true, Some(&refresh), None, None);
    assert_eq!(combined["binary_updated"], true);
    assert_eq!(combined["version"], "3.15.2");
    assert_eq!(
        combined["refresh_binary_version"], "3.15.2",
        "the single receipt must state which image ran the refresh: {combined}"
    );
    assert!(combined["user_level_store"].is_object(), "{combined}");

    // No swap: no refresh receipt to merge, and no stale version claimed.
    let solo = combined_update_receipt("3.15.2", false, None, None, None);
    assert_eq!(solo["binary_updated"], false);
    assert!(solo.get("refresh_binary_version").is_none(), "{solo}");
}

#[test]
fn post_swap_first_launch_time_is_kept_in_refresh_receipt() {
    let refresh = serde_json::json!({
        "refresh_binary_version": "3.28.2",
        "refresh_status": "complete",
    });
    let child_receipt = with_first_launch_ms(refresh, Some(4187));
    let parent_receipt = combined_update_receipt("3.28.2", true, Some(&child_receipt), None, None);
    assert_eq!(parent_receipt["binary_first_launch_ms"], 4187);
    assert_eq!(parent_receipt["refresh_binary_version"], "3.28.2");
    assert!(
        with_first_launch_ms(serde_json::json!({}), None)
            .get("binary_first_launch_ms")
            .is_none()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn installed_binary_quarantine_is_removed_before_hub_relaunch() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let home = tempfile::tempdir().expect("isolated update fixture");
    let binary = home.path().join("cas");
    std::fs::write(&binary, "fixture").unwrap();
    let path = CString::new(binary.as_os_str().as_bytes()).unwrap();
    let attribute = c"com.apple.quarantine";
    let value = b"0081;00000000;Cassy;";
    // SAFETY: The NUL-terminated path/name and value buffer remain valid.
    let result = unsafe {
        libc::setxattr(
            path.as_ptr(),
            attribute.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    assert_eq!(result, 0, "{}", std::io::Error::last_os_error());

    remove_quarantine_if_present(&binary).unwrap();
    remove_quarantine_if_present(&binary).unwrap();
    // SAFETY: The path/name pointers are valid and a null output requests size.
    let remaining = unsafe {
        libc::getxattr(
            path.as_ptr(),
            attribute.as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            0,
        )
    };
    assert_eq!(remaining, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ENOATTR)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn post_swap_age_includes_process_creation_before_cli_entry() {
    assert!(post_swap_first_launch_ms().unwrap() > 0);
}

#[test]
fn update_receipt_proves_the_hub_version_transition_and_manager() {
    let restart = HubRestartOutcome {
        previous_version: Some("3.26.0".to_owned()),
        current_version: Some("3.27.0".to_owned()),
        service_managed: true,
        prior_state: "unresponsive".to_owned(),
        action: "restarted".to_owned(),
        verified: true,
        loopback_verified: true,
        transport_verified: Some(true),
        public_url: Some("https://hub.tail.ts.net/".to_owned()),
        ..Default::default()
    };
    let receipt = combined_update_receipt(
        "3.27.0",
        true,
        None,
        None,
        Some(&restart),
    );

    assert_eq!(receipt["hub_restart"]["from_version"], "3.26.0");
    assert_eq!(receipt["hub_restart"]["to_version"], "3.27.0");
    assert_eq!(receipt["hub_restart"]["via"], "service");
    assert_eq!(receipt["hub_restart"]["prior_state"], "unresponsive");
    assert_eq!(receipt["hub_restart"]["action"], "restarted");
    assert_eq!(receipt["hub_restart"]["verified"], true);
    assert_eq!(receipt["hub_restart"]["transport_verified"], true);
    assert_eq!(receipt["hub_restart"]["public_url"], "https://hub.tail.ts.net/");
}

#[test]
fn failed_serve_publication_still_refreshes_projects_and_reports_update_error() {
    let transport_error = "cas update: Tailscale Serve publication failed: tailscale CLI is unavailable; hub remains loopback-only; run `cas hub restart --tailscale-serve`";
    let mut refreshed = false;
    let (refresh, reported_error) = refresh_after_hub_restart(
        HubRestartOutcome {
            transport_error: Some(transport_error.to_owned()),
            ..Default::default()
        },
        |error| {
            assert_eq!(error, Some(transport_error));
            refreshed = true;
            Ok::<_, anyhow::Error>(serde_json::json!({"projects": ["refreshed"]}))
        },
    )
    .expect("a transport warning must not prevent refresh");

    assert!(refreshed, "project refresh must continue after Serve failure");
    let receipt = combined_update_receipt(
        "3.15.2",
        false,
        Some(&refresh),
        reported_error.as_deref(),
        None,
    );
    assert_eq!(receipt["hub_transport"]["status"], "error");
    assert_eq!(receipt["hub_transport"]["message"], transport_error);
    let refresh_receipt = project_refresh_receipt_json(
        &[],
        &ProjectPhase::Ok("up to date".to_owned()),
        &[],
        reported_error.as_deref(),
        None,
    );
    assert_eq!(refresh_receipt["hub_transport"]["status"], "error");
    assert_eq!(refresh_receipt["hub_transport"]["message"], transport_error);

    let report = RefreshReport {
        project_count: 1,
        failed_count: 0,
        skipped_unregistered: 0,
        elapsed: std::time::Duration::from_millis(5),
        ..Default::default()
    };
    let sweep = crate::cli::update::findings::collect(
        &[],
        &ProjectPhase::Ok("up to date".to_owned()),
        &[],
        None,
        Some(transport_error),
    );
    let report = RefreshReport {
        sweep: Some(sweep),
        ..report
    };
    let banner = render_plain_at(160, |fmt| print_sweep(fmt, &report, false));
    assert!(banner.contains("[ERROR] hub"), "{banner}");
    assert!(banner.contains("cas hub restart --tailscale-serve"), "{banner}");
}

#[cfg(unix)]
#[test]
fn post_swap_refresh_rejects_a_child_reporting_a_different_version() {
    let temp_dir = tempfile::tempdir().expect("create post-swap test directory");
    let installed_binary = temp_dir.path().join("cas-stale");
    // A stale `cas` answering instead of the binary we just installed.
    write_stub_binary(
        &installed_binary,
        "#!/bin/sh\nprintf '%s' '{\"refresh_binary_version\":\"3.15.1\",\"projects\":[]}'\n",
    );

    let error = run_post_swap_refresh(&installed_binary, "3.15.0", "3.15.2", true, false)
        .expect_err("a refresh performed by the wrong version must not read as converged");
    let message = format!("{error:#}");
    assert!(message.contains("3.15.1") && message.contains("3.15.2"), "{message}");
    assert!(message.contains("cas update"), "{message}");
}

#[test]
fn version_verification_accepts_only_the_installed_version() {
    let binary = Path::new("/usr/local/bin/cas");
    assert!(verify_refresh_binary_version(Some("3.15.2"), "3.15.2", binary).is_ok());
    assert!(verify_refresh_binary_version(Some(" 3.15.2 "), "3.15.2", binary).is_ok());
    assert!(verify_refresh_binary_version(Some("3.15.1"), "3.15.2", binary).is_err());
    assert!(
        verify_refresh_binary_version(None, "3.15.2", binary).is_err(),
        "a child that reports no version proves nothing"
    );
}

#[test]
fn reported_version_is_the_semver_not_the_build_date() {
    // The real shapes `cas --version` prints.
    assert_eq!(
        parse_reported_version("cas 3.15.5 (a94b6ac 2026-09-04)\n").as_deref(),
        Some("3.15.5")
    );
    assert_eq!(
        parse_reported_version("cas 2.27.0 (9b52e17-dirty 2026-07-16)\n").as_deref(),
        Some("2.27.0")
    );
    assert_eq!(parse_reported_version("cas 3.15.5\n").as_deref(), Some("3.15.5"));
    assert_eq!(parse_reported_version("v3.15.5").as_deref(), Some("3.15.5"));
    assert_eq!(
        parse_reported_version("cas 9.99.0-rc.1 (a94b6ac 2026-09-04)").as_deref(),
        Some("9.99.0-rc.1")
    );

    // Nothing that is a version means we cannot vouch for the child.
    assert_eq!(parse_reported_version("cas (a94b6ac 2026-09-04)"), None);
    assert_eq!(parse_reported_version(""), None);
    assert_eq!(parse_reported_version("2026-09-04"), None);
}

#[cfg(unix)]
#[test]
fn post_swap_refresh_accepts_the_real_version_line_and_still_rejects_a_stale_binary() {
    let temp_dir = tempfile::tempdir().expect("create post-swap version test directory");

    // The interactive path asks the installed binary for its version.
    let installed_binary = temp_dir.path().join("cas-current");
    write_stub_binary(
        &installed_binary,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then \
         printf 'cas 3.15.5 (a94b6ac 2026-09-04)\\n'; fi\nexit 0\n",
    );
    run_post_swap_refresh(&installed_binary, "3.15.4", "3.15.5", false, false)
        .expect("a correct refresh under the installed binary must read as converged");

    let stale_binary = temp_dir.path().join("cas-stale");
    write_stub_binary(
        &stale_binary,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then \
         printf 'cas 3.15.4 (0000000 2026-09-03)\\n'; fi\nexit 0\n",
    );
    let error = run_post_swap_refresh(&stale_binary, "3.15.4", "3.15.5", false, false)
        .expect_err("a refresh performed by the wrong version must not read as converged");
    let message = format!("{error:#}");
    assert!(message.contains("3.15.4") && message.contains("3.15.5"), "{message}");
}

#[test]
fn skipped_refresh_receipt_says_the_update_did_not_converge() {
    let receipt = skipped_refresh_receipt(
        "3.15.2",
        "binary updated to 3.15.2; refresh did not run — run `cas update` again",
    );

    assert_eq!(receipt["binary_updated"], true);
    assert_eq!(receipt["version"], "3.15.2");
    assert!(
        receipt["refresh_binary_version"].is_null(),
        "nothing refreshed, so no version may be claimed: {receipt}"
    );
    assert_eq!(receipt["refresh_status"], "skipped");
    assert!(
        receipt["message"].as_str().unwrap().contains("cas update"),
        "{receipt}"
    );
}

#[test]
fn non_tty_update_without_json_or_yes_fails_closed() {
    let args = update_test_args();
    let cli = update_test_cli(false);

    let error = configure_updater(&args, "3.17.1", &cli, false)
        .expect_err("a non-TTY update without --yes must fail before network access");
    assert!(
        error.to_string().contains("--yes") && error.to_string().contains("TTY"),
        "error should name the missing consent flag: {error:#}"
    );
}

#[test]
fn tty_update_without_yes_keeps_confirmation_and_human_output_enabled() {
    let args = update_test_args();
    let cli = update_test_cli(false);

    assert_eq!(
        update_interactivity(&args, &cli, true),
        // cas-70a8: CAS asks itself (confirm_install), so self_update never
        // prints its release chatter or its own prompt around the phase line.
        UpdateInteractivity {
            no_confirm: false,
            show_output: false,
            show_download_progress: false,
        }
    );
    // cas-70a8 QA: a failed install names the cause without self_update's
    // type prefix, and says the current binary is untouched.
    let download_error = "Download request failed with status: 500";
    let error = install_error(
        &self_update::errors::Error::Network(download_error.into()),
        "3.17.1",
        "9.9.9",
    );
    assert!(error.to_string().contains(download_error));
}

#[test]
fn json_update_from_fake_release_never_prompts_or_leaks_self_update_output() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("GITHUB_TOKEN", "fixture-token-not-a-secret");
    let cli = update_test_cli(true);

    #[cfg(unix)]
    let _output_lock = update_output_lock();
    let mut failures = Vec::new();
    for download_fails in [true, false] {
        let mut args = update_test_args();
        if !download_fails {
            // cas-a99a: exercise the reported full `cas --json update --yes`,
            // including latest-release selection, rather than a pinned version.
            args.version = None;
            args.yes = true;
        }
        let (base_url, server) = fake_release_source(download_fails);
        env.set("CAS_UPDATE_GITHUB_API_URL", &base_url);
        let (result, output) = capture_phase(true, || run_full_update(
            &cli,
            false,
            || perform_update(&args, "3.17.1", &cli),
            |_| panic!("failed install must not invoke the installed binary"),
            |_| panic!("failed install must not restart the hub"),
            |_, _| panic!("failed install must not refresh projects"),
        ));
        server.join().expect("loopback release/download fixture");
        let error = result.expect_err("download/extraction refusal must remain nonzero");
        let cause = format!("{error:#}");
        assert!(cause.contains("could not install Cassy 9.9.9"), "{cause}");
        assert!(
            cause.contains(if download_fails { "500" } else { "archive" }),
            "the failure must reach the intended download/extraction boundary: {cause}"
        );
        let document = serde_json::from_str::<serde_json::Value>(&output);
        match document {
            Ok(receipt) => {
                assert_eq!(receipt["binary_updated"], false, "{receipt}");
                assert_eq!(receipt["version"], "3.17.1", "{receipt}");
                assert_eq!(receipt["binary_status"], "failed", "{receipt}");
                assert_eq!(receipt["refresh_status"], "not_run", "{receipt}");
                assert_eq!(receipt["error"]["phase"], "binary", "{receipt}");
                assert_eq!(receipt["error"]["message"], cause);
                assert!(receipt.get("projects").is_none() && receipt.get("hub_restart").is_none(), "{receipt}");
            }
            Err(_) => failures.push(format!("download_fails={download_fails}: expected one JSON object, got {output:?}; error={error:#}")),
        }
        assert!(!output.contains("Do you want to continue?") && !output.contains("Checking target-arch") && !output.contains("Looking for tag"), "{output}");
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

fn fake_release_source(download_fails: bool) -> (String, thread::JoinHandle<()>) {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("bind fake release source");
    let base_url = format!("http://{}", server.server_addr());
    let release = format!(
        r#"{{
            "tag_name": "v9.9.9",
            "name": "9.9.9",
            "created_at": "2026-09-05T00:00:00Z",
            "assets": [{{
                "name": "cas-{target}.tar.gz",
                "url": "{base_url}/asset",
                "browser_download_url": "{base_url}/asset"
            }}]
        }}"#,
        base_url = base_url,
        target = self_update::get_target(),
    );
    let handle = thread::spawn(move || {
        loop {
            let request = server.recv_timeout(Duration::from_secs(10)).unwrap()
                .expect("updater must reach only the loopback release/download fixture");
            let asset = request.url() == "/asset";
            let response = if asset {
                // Neither fixture can yield an executable or replace the test binary.
                tiny_http::Response::from_string("not a release archive")
                    .with_status_code(if download_fails { 500 } else { 200 })
            } else {
                // Unpinned --yes resolves a release list; pinned updates and
                // the initial latest-release lookup request a single object.
                let body = if request.url().ends_with("/releases") {
                    format!("[{release}]")
                } else {
                    release.clone()
                };
                tiny_http::Response::from_string(body)
            };
            request.respond(response).expect("respond with fake release");
            if asset { break; }
        }
    });
    (base_url, handle)
}

/// cas-cef2 (GH #1242): the update says what happens to running factories.
#[test]
fn update_names_what_happens_to_running_factories_cas_cef2() {
    assert_eq!(running_factory_update_notice(&[], "9.99.1"), None);
    let notice = running_factory_update_notice(
        &[("pinned-session".into(), true), ("older-session".into(), false)],
        "9.99.1",
    )
    .expect("running sessions get a notice");

    assert!(notice.contains("pinned-session"), "{notice}");
    assert!(notice.contains("older-session"), "{notice}");
    assert!(notice.contains("9.99.1") && notice.contains("cas factory reexec --session <session>"), "{notice}");
}

#[test]
fn update_reaps_dead_metadata_without_touching_live_sessions_cas_9299() {
    use crate::ui::factory::{SessionManager, create_metadata, gui_socket_path, metadata_path};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let roots = env.home().join("empty-projects");
    std::fs::create_dir_all(&roots).unwrap();
    env.set("CAS_PROJECT_ROOTS", &roots);
    env.remove("CAS_ROOT");
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    let mut child = crate::bounded_process::Command::new("true").spawn().unwrap();
    let dead = child.id();
    assert!(child.wait().unwrap().success());
    let manager = SessionManager::new();
    for (name, pid) in [
        ("dead9299", dead),
        ("held9299", dead),
        ("live9299", std::process::id()),
    ] {
        manager
            .save_metadata(&create_metadata(
                name,
                pid,
                "supervisor",
                &[],
                None,
                None,
                None,
            ))
            .unwrap();
    }
    for name in ["dead9299", "live9299"] {
        drop(std::os::unix::net::UnixListener::bind(gui_socket_path(name)).unwrap());
    }
    let held = std::os::unix::net::UnixListener::bind(gui_socket_path("held9299")).unwrap();
    let args = update_test_args();
    let run = || {
        refresh_all_projects_with_user_refresh(
            &args,
            &update_test_cli(true),
            None,
            None,
            None,
            None,
            || ProjectPhase::Skipped("isolated user phase".into()),
        )
        .unwrap()
    };
    run();
    assert!(
        !metadata_path("dead9299").exists(),
        "update must reap a proven-dead record"
    );
    assert!(
        metadata_path("held9299").exists(),
        "held metadata retains project attribution"
    );
    assert!(metadata_path("live9299").exists());
    assert!(gui_socket_path("live9299").exists());
    assert!(gui_socket_path("held9299").exists());
    assert_eq!(
        gui_socket_path("dead9299").exists(),
        !cfg!(any(target_os = "linux", target_os = "macos"))
    );
    std::fs::write(metadata_path("bad9299"), "incomplete receipt").unwrap();
    run();
    assert!(metadata_path("bad9299").exists());
    assert!(
        metadata_path("live9299").exists(),
        "repeat cleanup retains live ownership"
    );
    drop(held);
}
