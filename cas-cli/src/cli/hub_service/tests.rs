use super::*;

#[test]
fn launchd_unload_after_five_seconds_uses_whole_stop_budget() {
    let unloaded_at = Instant::now() + Duration::from_millis(5_050);
    wait_for_manager_unload(stop_deadline(), |_| {
        ManagerProbe::Observed(Instant::now() < unloaded_at)
    }).expect("a launchd job disappearing after five seconds must fit the fifteen-second Stop budget");
}

#[test]
fn successful_bootout_waits_for_loaded_job_to_disappear() {
    let mut calls = 0;
    wait_for_manager_unload(crate::bounded_process::Deadline::after(Duration::from_secs(1)), |_| {
        calls += 1;
        ManagerProbe::Observed(calls == 1)
    }).unwrap();
    assert_eq!(calls, 2);

    let error = wait_for_manager_unload(crate::bounded_process::Deadline::after(Duration::from_millis(10)), |_| {
        ManagerProbe::Observed(true)
    }).unwrap_err();

    let error = wait_for_manager_unload(crate::bounded_process::Deadline::after(Duration::from_secs(1)), |_| {
        ManagerProbe::TimedOut
    }).unwrap_err();
}

#[cfg(target_os = "linux")]
#[test]
fn unknown_manager_refuses_restart_before_service_mutation_cas_8ee8() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let fixture = tempfile::tempdir().unwrap();
    let manager = fixture.path().join("systemctl");
    let log = fixture.path().join("manager.log");
    crate::test_paths::warm_stub(
        &manager,
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$CAS_MANAGER_LOG"
if [ "$2" = "is-active" ]; then exec /usr/bin/tail -f /dev/null; fi
exit 0
"#,
    );
    env.set(SYSTEMCTL_PATH_ENV, &manager);
    env.set("CAS_MANAGER_LOG", &log);
    let unit = systemd_path().unwrap();
    write_service_file(&unit, LEGACY_SYSTEMD_UNIT).unwrap();
    let cli = Cli {
        json: false,
        full: false,
        verbose: false,
        command: None,
    };
    let started = Instant::now();
    let error = restart_supervised(&cli, true, 443).unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(2));

    assert_eq!(fs::read_to_string(&unit).unwrap(), LEGACY_SYSTEMD_UNIT);
    let calls = fs::read_to_string(&log).unwrap();
    assert!(calls.lines().any(|line| line.contains("is-active")));
    assert!(
        !calls
            .lines()
            .any(|line| line.contains("daemon-reload") || line.contains("restart"))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn service_report_keeps_timed_out_enablement_unknown_cas_8ee8() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let fixture = tempfile::tempdir().unwrap();
    let manager = fixture.path().join("systemctl");
    crate::test_paths::warm_stub(&manager, "#!/bin/sh\nexec /usr/bin/tail -f /dev/null\n");
    env.set(SYSTEMCTL_PATH_ENV, &manager);
    let report = report(
        ServicePlatform::Systemd,
        true,
        Some(ManagerProbe::Observed(true)),
        Some(systemd_path().unwrap()),
        None,
    )
    .unwrap();
    assert_eq!(report.active, Some(true));
    assert_eq!(report.enabled, None);
    assert_eq!(report.manager_warning, Some(MANAGER_TIMEOUT_WARNING));
    let json = serde_json::to_value(report).unwrap();
    assert!(json["enabled"].is_null());
    assert!(
        json["manager_warning"]
            .as_str()
            .unwrap()
            .contains("timed out")
    );
}
#[cfg(target_os = "linux")]
#[test]
fn unavailable_manager_preserves_manual_mode_and_installed_ownership_cas_8ee8() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let fixture = tempfile::tempdir().unwrap();
    let manager = fixture.path().join("systemctl");
    env.set(SYSTEMCTL_PATH_ENV, &manager);
    let paths = HubRuntimePaths::default_for_user().unwrap();
    // Exercise an unavailable manager even when the platform was
    // resolved before it disappeared, rather than only manual mode.
    assert_eq!(
        inactive_detached_warning_on(ServicePlatform::Systemd, &paths, None).unwrap(),
        None,
    );
    assert_eq!(inactive_detached_warning(&paths, None).unwrap(), None);
    write_service_file(&systemd_path().unwrap(), LEGACY_SYSTEMD_UNIT).unwrap();
    assert_eq!(
        inactive_detached_warning_on(ServicePlatform::Systemd, &paths, None).unwrap(),
        Some(MANAGER_UNAVAILABLE_WARNING),
    );
    assert_eq!(inactive_detached_warning(&paths, None).unwrap(), Some(MANAGER_UNAVAILABLE_WARNING));
    let cli = Cli { json: false, full: false, verbose: false, command: None };
    let _ = restart_supervised(&cli, false, 443).unwrap_err().to_string();
}

#[test]
fn profile_capture_failure_is_reported_without_failing_service_lifecycle() {
    let cause = "malformed host config";
    let warning = capture_launch_profiles_warning(Err(anyhow::anyhow!(cause)));
    assert!(warning.as_deref().unwrap().contains(cause));
    assert!(capture_launch_profiles_warning(Ok(())).is_none());
}

#[test]
fn service_install_dry_run_has_compact_summary_and_full_escape_cas_0051() {
    let path = Path::new("/Users/test/Library/LaunchAgents/dev.cas.commander-hub.plist");
    let definition = launchd_plist(
        Path::new("/Users/test/.local/bin/cas"),
        Path::new("/Users/test/.cas/hub/hub.log"),
        true,
        443,
    );
    let actions = launchd_preview_actions(path);

    let summary = human_dry_run(
        ServicePlatform::Launchd,
        path,
        &definition,
        &actions,
        false,
        false,
    );
    assert!(
        !summary.contains(&definition),
        "the default human preview should not dump the plist"
    );
    assert!(
        summary.contains("Would write: ~/Library/LaunchAgents/dev.cas.commander-hub.plist")
    );
    assert!(summary.contains("Would run: bootout (if present), bootstrap via launchctl"));
    assert!(summary.contains("Full definition: cas hub service install --dry-run --full"));
    assert!(summary.starts_with(
        "Cassy hub service (launchd) dry run - no files or manager state changed."
    ));
    assert!(summary.lines().all(|line| line.len() <= 80), "{summary}");

    let full = human_dry_run(
        ServicePlatform::Launchd,
        path,
        &definition,
        &actions,
        true,
        false,
    );
    assert!(full.contains(&definition));
    assert!(full.contains(path.to_str().unwrap()));
}

#[test]
fn update_refuses_stale_launchd_binary_cas_94fb() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("hub.plist");
    let definition = include_str!("../../../tests/fixtures/hub-service-launchd.plist");
    fs::write(&path, definition).unwrap();
    let error = refresh_installed_service_at(
        ServicePlatform::Launchd,
        &path,
        true,
        Path::new("/Users/test/.local/bin/cas"),
    )
    .unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("/opt/cas/bin/cas"), "{message}");
    assert!(message.contains("/Users/test/.local/bin/cas"), "{message}");
    assert!(message.contains("cas hub service install"), "{message}");
    assert_eq!(fs::read_to_string(&path).unwrap(), definition);
    assert!(
        !refresh_installed_service_at(
            ServicePlatform::Launchd,
            &path,
            true,
            Path::new("/opt/cas/bin/cas"),
        )
        .unwrap()
    );
}

#[test]
fn update_refuses_stale_systemd_binary_cas_94fb() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("hub.service");
    let definition = include_str!("../../../tests/fixtures/hub-service-systemd.service");
    fs::write(&path, definition).unwrap();
    let error = refresh_installed_service_at(
        ServicePlatform::Systemd,
        &path,
        true,
        Path::new("/home/test/.local/bin/cas"),
    )
    .unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("/opt/cas/bin/cas"), "{message}");
    assert!(message.contains("/home/test/.local/bin/cas"), "{message}");
    assert!(message.contains("cas hub service install"), "{message}");
    assert_eq!(fs::read_to_string(&path).unwrap(), definition);
    assert!(
        !refresh_installed_service_at(
            ServicePlatform::Systemd,
            &path,
            true,
            Path::new("/opt/cas/bin/cas"),
        )
        .unwrap()
    );
}

#[test]
fn systemd_update_accepts_deleted_process_path_cas_94fb() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("hub.service");
    let definition = include_str!("../../../tests/fixtures/hub-service-systemd.service");
    fs::write(&path, definition).unwrap();
    assert!(
        !refresh_installed_service_at(
            ServicePlatform::Systemd,
            &path,
            true,
            Path::new("/opt/cas/bin/cas (deleted)"),
        )
        .expect("a renamed process image still identifies the installed cas")
    );
    let error = refresh_installed_service_at(
        ServicePlatform::Systemd,
        &path,
        true,
        Path::new("/different/cas (deleted)"),
    )
    .unwrap_err();

    assert_eq!(fs::read_to_string(&path).unwrap(), definition);
}

#[test]
fn service_activation_reports_starting_until_ready_cas_94fb() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let activation = report(
        ServicePlatform::Launchd,
        true,
        Some(ManagerProbe::Observed(true)),
        None,
        None,
    )
    .unwrap()
    .after_start();
    assert!(!activation.hub_running);
    assert_eq!(activation.hub_state, "starting");
    let json = serde_json::to_value(activation).unwrap();
    assert_eq!(json["hub_state"], "starting");
    assert_eq!(json["hub_running"], false);
    let paths = HubRuntimePaths::default_for_user().unwrap();
    let mut lock = paths.acquire_instance_lock().unwrap();
    let starting = report(ServicePlatform::Launchd, true, Some(ManagerProbe::Observed(true)), None, None).unwrap();
    assert_eq!(starting.hub_state, "starting", "plain status before a process record exists");
    let process: HubProcessRecord = serde_json::from_value(serde_json::json!({
        "pid": std::process::id(), "bind": "127.0.0.1", "port": 0,
        "version": env!("CARGO_PKG_VERSION"), "started_at": chrono::Utc::now().to_rfc3339(),
    })).unwrap();
    paths.write_process_record(&process).unwrap();
    let starting = report(ServicePlatform::Launchd, true, Some(ManagerProbe::Observed(true)), None, None).unwrap();
    assert_eq!(starting.hub_state, "starting", "plain status with a startup record");
    assert!(!starting.hub_running);
    lock.set_phase("stopping").unwrap();
    let stopping = report(ServicePlatform::Launchd, true, Some(ManagerProbe::Observed(true)), None, None).unwrap();
    assert_eq!(stopping.hub_state, "stopping");
    drop(lock);
    // The fixture process stays alive; remove metadata as though that
    // process had exited so the lock-owner fallback cannot still see it.
    fs::remove_file(paths.lock_path()).unwrap();
    paths.remove_process_record().unwrap();
    let stopped = report(ServicePlatform::Launchd, true, Some(ManagerProbe::Observed(false)), None, None).unwrap();
    assert_eq!(stopped.hub_state, "not_running");
}

#[test]
fn launchd_plist_is_a_secret_free_golden_with_tailscale_round_trip() {
    let plist = launchd_plist(
        Path::new("/opt/cas/bin/cas"),
        Path::new("/Users/test/.cas/hub/hub.log"),
        true,
        8443,
    );
    assert_eq!(
        plist,
        include_str!("../../../tests/fixtures/hub-service-launchd.plist")
    );
    assert!(plist.contains("<string>--tailscale-serve</string>"));
    assert!(plist.contains("<string>8443</string>"));
    assert!(plist.contains("<string>127.0.0.1</string>"));
    assert!(plist.contains("<key>StandardOutPath</key>"));
    assert!(plist.contains("<key>StandardErrorPath</key>"));
    assert!(plist.contains("/Users/test/.cas/hub/hub.log"));
    assert!(!plist.to_ascii_lowercase().contains("token"));
    assert!(!plist.contains("auth.json"));
}

#[test]
fn launchd_publication_rewrite_round_trips_and_preserves_other_keys() {
    let original = launchd_plist(
        Path::new("/opt/cas/bin/cas"),
        Path::new("/Users/test/.cas/hub/hub.log"),
        false,
        443,
    );
    let enabled = rewrite_launchd_publication_flags(&original, true, 8443).unwrap();
    assert!(enabled.contains("<string>--tailscale-serve</string>"));
    assert!(enabled.contains("<string>8443</string>"));
    assert_eq!(
        rewrite_launchd_publication_flags(&enabled, true, 9443)
            .unwrap()
            .matches("<string>--tailscale-serve</string>")
            .count(),
        1
    );
    let disabled = rewrite_launchd_publication_flags(&enabled, false, 443).unwrap();
    assert!(!disabled.contains("--tailscale-serve"));
    assert!(!disabled.contains("8443"));
    assert!(disabled.contains("<key>KeepAlive</key>"));
    assert!(disabled.contains("/Users/test/.cas/hub/hub.log"));
    assert_eq!(
        rewrite_launchd_publication_flags(&disabled, true, 8443).unwrap(),
        enabled
    );
    let custom = original
        .replace("<integer>8192</integer>", "<integer>16384</integer>")
        .replace(
            &launchd_file_limit_block("HardResourceLimits", HUB_FILE_LIMIT)
                .replace("8192", "16384"),
            "",
        );
    let repaired = rewrite_launchd_publication_flags(&custom, true, 8443).unwrap();
    for key in ["SoftResourceLimits", "HardResourceLimits"] {
        let dict = repaired
            .split(&format!("<key>{key}</key>"))
            .nth(1)
            .unwrap()
            .split("<dict>")
            .nth(1)
            .unwrap()
            .split("</dict>")
            .next()
            .unwrap();
        assert!(dict.contains("<integer>16384</integer>"), "{key}: {dict}");
    }
    assert_eq!(
        rewrite_launchd_publication_flags(&repaired, true, 8443).unwrap(),
        repaired
    );
}

#[test]
fn launchd_publication_rewrite_rejects_malformed_arguments() {
    let plist = "<key>ProgramArguments</key><array><integer>3</integer></array>";
    assert!(rewrite_launchd_publication_flags(plist, true, 443).is_err());
}

#[test]
fn launchd_publication_repair_adds_cli_path_to_older_plist() {
    let old = launchd_plist(
        Path::new("/opt/cas/bin/cas"),
        Path::new("/Users/test/.cas/hub/hub.log"),
        false,
        443,
    );
    let old = old.replace(
        &format!(
            "  <key>EnvironmentVariables</key>\n  <dict>\n    <key>PATH</key>\n    <string>{LAUNCHD_CLI_PATH}</string>\n    <key>TERM</key>\n    <string>dumb</string>\n    <key>TAILSCALE_BE_CLI</key>\n    <string>1</string>\n  </dict>\n"
        ),
        "",
    );
    // A plist installed before cas-6cc6 has no file limits either.
    let old = ["SoftResourceLimits", "HardResourceLimits"]
        .into_iter()
        .fold(old, |plist, limits| {
            plist.replace(
                &format!(
                    "  <key>{limits}</key>\n  <dict>\n    <key>NumberOfFiles</key>\n    <integer>8192</integer>\n  </dict>\n"
                ),
                "",
            )
        });
    assert!(!old.contains("NumberOfFiles"));
    let repaired = rewrite_launchd_publication_flags(&old, true, 8443).unwrap();
    assert!(repaired.contains(LAUNCHD_CLI_PATH));
    assert!(repaired.contains("<key>TERM</key>\n    <string>dumb</string>"));
    assert!(repaired.contains("<string>--tailscale-serve</string>"));
    assert_eq!(
        repaired.matches("<key>NumberOfFiles</key>").count(),
        2,
        "{repaired}"
    );
    for empty in ["<dict/>", "<dict></dict>", "<dict> </dict>"] {
        let existing = ["SoftResourceLimits", "HardResourceLimits"]
            .into_iter()
            .fold(repaired.clone(), |plist, key| {
                plist.replace(
                    &launchd_file_limit_block(key, HUB_FILE_LIMIT),
                    &format!("  <key>{key}</key>\n  {empty}\n"),
                )
            });
        let fixed = rewrite_launchd_publication_flags(&existing, true, 8443).unwrap();
        for key in ["SoftResourceLimits", "HardResourceLimits"] {
            let dict = fixed
                .split(&format!("<key>{key}</key>"))
                .nth(1)
                .unwrap()
                .split("<dict>")
                .nth(1)
                .unwrap()
                .split("</dict>")
                .next()
                .unwrap();
            assert!(
                dict.contains("<key>NumberOfFiles</key>"),
                "{empty}: {key}: {dict}"
            );
            assert!(dict.contains("<integer>8192</integer>"), "{dict}");
        }
        assert_eq!(
            rewrite_launchd_publication_flags(&fixed, true, 8443).unwrap(),
            fixed
        );
    }
    assert_eq!(
        rewrite_launchd_publication_flags(&repaired, true, 8443).unwrap(),
        repaired,
        "a current plist must not count as stale"
    );
    // plutil and PlistBuddy save tab-indented plists, as on prowl.
    let tabbed = ["SoftResourceLimits", "HardResourceLimits"]
        .into_iter()
        .fold(
            launchd_plist(
                Path::new("/opt/cas/bin/cas"),
                Path::new("/Users/test/.cas/hub/hub.log"),
                true,
                8443,
            ),
            |plist, limits| {
                plist.replace(&launchd_file_limit_block(limits, HUB_FILE_LIMIT), "")
            },
        )
        .replace("\n    ", "\n\t\t")
        .replace("\n  ", "\n\t");
    assert!(!tabbed.contains("NumberOfFiles") && !tabbed.contains("\n  <key>"));
    let repaired = rewrite_launchd_publication_flags(&tabbed, true, 8443).unwrap();
    assert_eq!(
        repaired.matches("<key>NumberOfFiles</key>").count(),
        2,
        "{repaired}"
    );
}

#[test]
fn launchd_publication_repair_adds_missing_path_inside_existing_environment() {
    let original = launchd_plist(
        Path::new("/opt/cas/bin/cas"),
        Path::new("/Users/test/.cas/hub/hub.log"),
        false,
        443,
    );
    let existing = original.replace(
        &format!("    <key>PATH</key>\n    <string>{LAUNCHD_CLI_PATH}</string>"),
        "    <key>HOME</key>\n    <string>/Users/test</string>",
    );
    let repaired = rewrite_launchd_publication_flags(&existing, true, 8443).unwrap();
    assert_eq!(
        repaired.matches("<key>EnvironmentVariables</key>").count(),
        1
    );
    assert!(repaired.contains("<key>HOME</key>\n    <string>/Users/test</string>"));
    assert!(repaired.contains(&format!(
        "<key>PATH</key>\n    <string>{LAUNCHD_CLI_PATH}</string>"
    )));
}

#[test]
fn launchd_publication_repair_preserves_operator_path() {
    let original = launchd_plist(
        Path::new("/opt/cas/bin/cas"),
        Path::new("/Users/test/.cas/hub/hub.log"),
        false,
        443,
    );
    let custom_path = "/custom/bin:/usr/bin:/bin";
    let existing = original.replace(LAUNCHD_CLI_PATH, custom_path);
    let repaired = rewrite_launchd_publication_flags(&existing, true, 8443).unwrap();
    assert!(repaired.contains(&format!("<string>{custom_path}</string>")));
    assert!(!repaired.contains(LAUNCHD_CLI_PATH));
    assert_eq!(repaired.matches("<key>PATH</key>").count(), 1);
}

#[test]
fn launchd_publication_repair_expands_empty_environment_dict() {
    let original = launchd_plist(
        Path::new("/opt/cas/bin/cas"),
        Path::new("/Users/test/.cas/hub/hub.log"),
        false,
        443,
    );
    let existing = original.replace(
        &format!(
            "<dict>\n    <key>PATH</key>\n    <string>{LAUNCHD_CLI_PATH}</string>\n    <key>TERM</key>\n    <string>dumb</string>\n    <key>TAILSCALE_BE_CLI</key>\n    <string>1</string>\n  </dict>"
        ),
        "<dict/>",
    );
    let repaired = rewrite_launchd_publication_flags(&existing, true, 8443).unwrap();
    assert!(repaired.contains(&format!(
        "<key>PATH</key>\n    <string>{LAUNCHD_CLI_PATH}</string>"
    )));
    assert!(!repaired.contains("<dict/>"));
}

#[test]
fn launchd_restart_repairs_legacy_environment_without_publication_change() {
    let current = launchd_plist(
        Path::new("/opt/cas/bin/cas"),
        Path::new("/Users/test/.cas/hub/hub.log"),
        true,
        8443,
    );
    let legacy = current.replace("    <key>TERM</key>\n    <string>dumb</string>\n", "")
        .replace("    <key>TAILSCALE_BE_CLI</key>\n    <string>1</string>\n", "");
    assert_eq!(ensure_launchd_cli_environment(&legacy).unwrap(), current);
    let legacy = current.replace(
        &format!("  <key>EnvironmentVariables</key>\n  <dict>\n    <key>PATH</key>\n    <string>{LAUNCHD_CLI_PATH}</string>\n    <key>TERM</key>\n    <string>dumb</string>\n    <key>TAILSCALE_BE_CLI</key>\n    <string>1</string>\n  </dict>\n"),
        "",
    );
    assert_eq!(ensure_launchd_cli_environment(&legacy).unwrap(), current);
}

#[test]
fn service_publication_rewrites_preserve_custom_settings_and_opt_out() {
    let old = LEGACY_SYSTEMD_UNIT
        .replace(
            "--tailscale-serve --tailscale-serve-port 8443",
            "--no-tailscale-serve",
        )
        .replace(
            "RestartSec=3",
            "RestartSec=7\nEnvironment=OPERATOR_SETTING=kept",
        );
    let old = old.replace("/opt/cas/bin/cas", "\"/opt/cas  dir/bin/cas\"");
    let enabled = rewrite_systemd_publication_flags(&old, true, 8443).unwrap();
    assert!(
        enabled.contains("\"/opt/cas  dir/bin/cas\""),
        "quoted executable must survive byte-for-byte"
    );
    assert!(enabled.contains("--tailscale-serve --tailscale-serve-port 8443"));
    assert!(enabled.contains("RestartSec=7\nEnvironment=OPERATOR_SETTING=kept"));
    let disabled = rewrite_systemd_publication_flags(&enabled, false, 443).unwrap();
    assert!(disabled.contains("--no-tailscale-serve"));
    assert!(!disabled.contains("--tailscale-serve "));
    assert_eq!(
        rewrite_systemd_publication_flags(&disabled, false, 443).unwrap(),
        disabled
    );
    let plist = launchd_plist(
        Path::new("/opt/cas/bin/cas"),
        Path::new("/tmp/hub.log"),
        false,
        443,
    );
    assert!(plist.contains("--no-tailscale-serve"));
    let published = rewrite_launchd_publication_flags(&plist, true, 8443).unwrap();
    assert!(!published.contains("--no-tailscale-serve"));
    assert_eq!(service_https_port(&published), 8443);
    let loopback = rewrite_launchd_publication_flags(&published, false, 443).unwrap();
    assert!(loopback.contains("--no-tailscale-serve"));
    assert!(!loopback.contains("<string>--tailscale-serve</string>"));
}

#[test]
fn detached_takeover_handles_inactive_service_and_old_wedged_holders() {
    let owner = HubLockHolder {
        pid: 42,
        age: None,
        phase: Some("running".into()),
        command: Some("/opt/cas/bin/cas hub serve --port 4173".into()),
    };
    let mut record: HubProcessRecord = serde_json::from_value(serde_json::json!({
        "pid":42,"bind":"127.0.0.1","port":4173,"version":"3.27.0",
        "started_at":"2026-09-23T21:00:00Z","launched_by":"update"
    }))
    .unwrap();
    assert_eq!(
        detached_hub_takeover(None, &owner, false),
        DetachedTakeover::Stop
    );
    assert_eq!(
        detached_hub_takeover(Some(&record), &owner, false),
        DetachedTakeover::Stop
    );
    assert_eq!(
        detached_hub_takeover(Some(&record), &owner, false),
        DetachedTakeover::Stop
    );
    let old_wedged = HubLockHolder {
        phase: None,
        ..owner.clone()
    };
    assert_eq!(
        detached_hub_takeover(Some(&record), &old_wedged, false),
        DetachedTakeover::Stop
    );
    record.launched_by = Some("service".into());
    assert_eq!(
        detached_hub_takeover(Some(&record), &owner, true),
        DetachedTakeover::None
    );
    assert_eq!(
        detached_hub_takeover(Some(&record), &owner, false),
        DetachedTakeover::Stop
    );
    record.pid = 43;
    assert_eq!(
        detached_hub_takeover(Some(&record), &owner, false),
        DetachedTakeover::Stop
    );
    let unknown = HubLockHolder {
        command: None,
        ..owner
    };
    assert_eq!(
        detached_hub_takeover(Some(&record), &unknown, false),
        DetachedTakeover::Refuse
    );
    record.pid = 42;
    assert_eq!(
        detached_hub_takeover(Some(&record), &unknown, false),
        DetachedTakeover::Stop
    );
    assert!(
        describe_holders(&[unknown])
            .contains("pid 42 (phase running, age unknown age, command unknown)")
    );
}

#[test]
fn systemd_unit_is_a_secret_free_golden_with_loopback_only_bind() {
    let unit = systemd_unit(Path::new("/opt/cas/bin/cas"), true, 8443);
    assert_eq!(
        unit,
        include_str!("../../../tests/fixtures/hub-service-systemd.service")
    );
    assert!(unit.contains("ExecStart=/opt/cas/bin/cas hub serve --bind 127.0.0.1 --port 4173 --launched-by service --tailscale-serve --tailscale-serve-port 8443"));
    assert!(!unit.to_ascii_lowercase().contains("token"));
    assert!(!unit.contains("credentials"));
    assert!(unit.contains("StandardOutput=append:%h/.cas/hub/hub.log"));
    assert!(unit.contains("StandardError=journal"));
}

/// The unit as generated before cas-621ec, with `Restart=on-failure` only.
const LEGACY_SYSTEMD_UNIT: &str = "[Unit]\nDescription=Cassy Commander hub\nAfter=network-online.target tailscaled.service\nWants=network-online.target\n\n[Service]\nType=simple\nExecStart=/opt/cas/bin/cas hub serve --bind 127.0.0.1 --port 4173 --launched-by service --tailscale-serve --tailscale-serve-port 8443\nRestart=on-failure\nRestartSec=3\nStandardOutput=append:%h/.cas/hub/hub.log\nStandardError=append:%h/.cas/hub/hub.log\n\n[Install]\nWantedBy=default.target\n";

fn service_lines(unit: &str) -> Vec<&str> {
    unit.lines()
        .skip_while(|line| *line != "[Service]")
        .take_while(|line| !line.is_empty())
        .collect()
}

#[test]
fn systemd_unit_restarts_after_a_signal_death_but_not_a_deliberate_stop() {
    let unit = systemd_unit(Path::new("/opt/cas/bin/cas"), false, 443);
    let service = service_lines(&unit);
    // systemd treats SIGHUP/SIGINT/SIGTERM/SIGPIPE deaths as clean, so
    // Restart=on-failure alone left a SIGPIPE-killed hub dead.
    assert!(service.contains(&"Restart=on-failure"), "{unit}");
    let forced = service
        .iter()
        .find_map(|line| line.strip_prefix("RestartForceExitStatus="))
        .expect("unit forces restart after clean-classed signals");
    let forced: Vec<&str> = forced.split_whitespace().collect();
    for signal in ["SIGPIPE", "SIGHUP", "SIGINT"] {
        assert!(forced.contains(&signal), "{signal} missing from {forced:?}");
    }
    // `systemctl stop` and `cas hub stop` send SIGTERM and mean "stay
    // stopped"; forcing a restart on it would undo an explicit stop.
    assert!(!forced.contains(&"SIGTERM"), "{forced:?}");
    assert!(service.contains(&"RestartSec=3"), "{unit}");
}

#[test]
fn legacy_systemd_unit_upgrades_to_the_current_template() {
    let upgraded =
        upgrade_systemd_restart_policy(LEGACY_SYSTEMD_UNIT).expect("legacy unit needs upgrade");
    let service = service_lines(&upgraded);
    assert!(service.contains(&"CPUWeight=1000"), "{upgraded}");
    assert!(service.contains(&"MemoryLow=1G"), "{upgraded}");
    assert_eq!(
        upgraded,
        systemd_unit(Path::new("/opt/cas/bin/cas"), true, 8443)
    );
    assert_eq!(
        upgrade_systemd_restart_policy(&upgraded),
        None,
        "upgrade is idempotent"
    );
    // A unit from before cas-6cc6 already has the restart policy but no
    // file limit, so it is stale too.
    let current = systemd_unit(Path::new("/opt/cas/bin/cas"), true, 8443);
    let pre_limit = current.replace("LimitNOFILE=8192\n", "");
    assert_eq!(
        upgrade_systemd_restart_policy(&pre_limit).as_deref(),
        Some(current.as_str())
    );
    let pre_journal = current.replace("StandardError=journal", "StandardError=append:%h/.cas/hub/hub.log");
    assert_eq!(upgrade_systemd_restart_policy(&pre_journal).as_deref(), Some(current.as_str()));
    let pre_isolation = current.replace("CPUWeight=1000\nMemoryLow=1G\n", "");
    assert_eq!(
        upgrade_systemd_restart_policy(&pre_isolation).as_deref(),
        Some(current.as_str()),
        "existing units also acquire the hub resource reservation"
    );
    assert_eq!(
        upgrade_systemd_restart_policy(&systemd_unit(
            Path::new("/opt/cas/bin/cas"),
            false,
            443
        )),
        None,
        "a current unit is left alone"
    );
}

#[test]
fn systemd_restart_upgrade_preserves_operator_edits_and_replaces_stale_lists() {
    let edited = LEGACY_SYSTEMD_UNIT.replace(
        "RestartSec=3\n",
        "RestartSec=10\nEnvironment=TAILSCALE=/opt/ts/bin/tailscale\nCPUWeight=80\nMemoryLow=2G\n",
    );
    let edited = edited.replace("StandardError=append:%h/.cas/hub/hub.log", "StandardError=journal+console");
    let upgraded = upgrade_systemd_restart_policy(&edited).unwrap();
    assert!(upgraded.contains("StandardError=journal+console"));
    let service = service_lines(&upgraded);
    assert!(service.contains(&"CPUWeight=80"), "{upgraded}");
    assert!(service.contains(&"MemoryLow=2G"), "{upgraded}");
    assert!(!service.contains(&"CPUWeight=1000"), "{upgraded}");
    assert!(!service.contains(&"MemoryLow=1G"), "{upgraded}");
    assert!(upgraded.contains("RestartSec=10\nEnvironment=TAILSCALE=/opt/ts/bin/tailscale\n"));
    assert!(upgraded.contains(
        "Restart=on-failure\nRestartForceExitStatus=SIGHUP SIGINT SIGPIPE\nRestartSec=10\n"
    ));

    let stale = LEGACY_SYSTEMD_UNIT.replace(
        "RestartSec=3\n",
        "RestartSec=3\nRestartForceExitStatus=SIGHUP\n",
    );
    let upgraded = upgrade_systemd_restart_policy(&stale).unwrap();
    assert_eq!(
        upgraded.matches("RestartForceExitStatus=").count(),
        1,
        "{upgraded}"
    );
    assert!(upgraded.contains("RestartForceExitStatus=SIGHUP SIGINT SIGPIPE\n"));

    let no_restart_line = LEGACY_SYSTEMD_UNIT.replace("Restart=on-failure\n", "");
    let upgraded = upgrade_systemd_restart_policy(&no_restart_line).unwrap();
    assert!(upgraded.contains(
        "[Service]\nRestart=on-failure\nRestartForceExitStatus=SIGHUP SIGINT SIGPIPE\nType=simple\n"
    ));

    assert_eq!(
        upgrade_systemd_restart_policy("[Unit]\nDescription=not a service\n"),
        None
    );
}

#[test]
fn launchd_plist_keeps_the_hub_alive_after_any_exit() {
    let plist = launchd_plist(
        Path::new("/opt/cas/bin/cas"),
        Path::new("/Users/test/.cas/hub/hub.log"),
        false,
        443,
    );
    // KeepAlive=true relaunches on every exit, signal deaths included; it
    // is launchd's equivalent of the systemd force-restart list.
    assert!(plist.contains("<key>KeepAlive</key>\n  <true/>"), "{plist}");
    // launchd's default soft limit of 256 files let the hub hit EMFILE
    // under Commander bursts (cas-6cc6).
    for limits in ["SoftResourceLimits", "HardResourceLimits"] {
        assert!(
            plist.contains(&format!(
                "<key>{limits}</key>\n  <dict>\n    <key>NumberOfFiles</key>\n    <integer>8192</integer>\n  </dict>"
            )),
            "{plist}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn installed_legacy_unit_is_rewritten_and_reloaded_once() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let fixture = tempfile::tempdir().unwrap();
    let systemctl = fixture.path().join("systemctl");
    crate::test_paths::warm_stub(
        &systemctl,
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$CAS_SYSTEMCTL_LOG"
exit 0
"#,
    );
    env.set(SYSTEMCTL_PATH_ENV, &systemctl);
    let log = fixture.path().join("systemctl.log");
    env.set("CAS_SYSTEMCTL_LOG", &log);
    let unit = fixture.path().join("cas-hub.service");
    write_service_file(&unit, LEGACY_SYSTEMD_UNIT).unwrap();

    assert!(
        refresh_systemd_unit(&unit).unwrap(),
        "legacy unit is rewritten"
    );
    assert_eq!(
        fs::read_to_string(&unit).unwrap(),
        systemd_unit(Path::new("/opt/cas/bin/cas"), true, 8443)
    );
    assert!(
        !refresh_systemd_unit(&unit).unwrap(),
        "current unit is left alone"
    );
    let reloads = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .filter(|line| *line == "--user daemon-reload")
        .count();
    assert_eq!(reloads, 1);
}


#[test]
fn service_definition_detection_distinguishes_serve_arguments() {
    let temp = tempfile::tempdir().unwrap();
    let loopback = temp.path().join("loopback.service");
    let published = temp.path().join("published.service");
    fs::write(&loopback, "ExecStart=/opt/cas/bin/cas hub serve\n").unwrap();
    fs::write(
        &published,
        "ExecStart=/opt/cas/bin/cas hub serve --tailscale-serve\n",
    )
    .unwrap();

    assert!(!service_file_requests_tailscale(&loopback).unwrap());
    assert!(service_file_requests_tailscale(&published).unwrap());
}

/// cas-93356: `cas update` moves a hotfixed hub to the new release and clears
/// the pin, so the drift check passes. A link it cannot prove is its own stays
/// put, and that drift check still refuses it.
#[test]
fn update_advances_only_a_proven_hub_pin_cas_93356() {
    let dir = tempfile::tempdir().unwrap();
    let installed = dir.path().join("bin/cas");
    let slot = dir.path().join("hub/versions/abc/cas");
    let other = dir.path().join("elsewhere/cas");
    for binary in [&installed, &slot, &other] {
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::write(binary, "binary").unwrap();
    }
    let current = dir.path().join("hub/current");
    let state = dir.path().join("state");
    fs::create_dir_all(&state).unwrap();
    let receipt = state.join("hub-pin.json");
    let unit = format!("[Service]\nExecStart={} hub serve\n", current.display());

    std::os::unix::fs::symlink(&other, &current).unwrap();
    assert!(!advance_managed_hub_pin_at(&current, &state, &installed).unwrap(), "no receipt");
    fs::write(&receipt, serde_json::json!({"slot": slot}).to_string()).unwrap();
    assert!(!advance_managed_hub_pin_at(&current, &state, &installed).unwrap(), "receipt names another target");
    assert_eq!(fs::read_link(&current).unwrap(), other);
    assert!(receipt.exists());
    assert!(require_installed_service_binary(ServicePlatform::Systemd, &unit, &installed).is_err());

    fs::remove_file(&current).unwrap();
    std::os::unix::fs::symlink(&slot, &current).unwrap();
    assert!(advance_managed_hub_pin_at(&current, &state, &installed).unwrap());
    assert_eq!(fs::read_link(&current).unwrap(), installed);
    assert!(!receipt.exists(), "the update clears the hotfix pin");
    require_installed_service_binary(ServicePlatform::Systemd, &unit, &installed).unwrap();
    assert!(!advance_managed_hub_pin_at(&current, &state, &installed).unwrap(), "nothing left to advance");
}

/// cas-889c: a rollback that finishes between the first check and the lock
/// has already decided where the hub runs; the update must not overwrite it.
#[test]
fn update_rechecks_the_hub_pin_under_the_lock_cas_889c() {
    let dir = tempfile::tempdir().unwrap();
    let slot = dir.path().join("versions/abc/cas");
    let rolled_back = dir.path().join("released/cas");
    let installed = dir.path().join("bin/cas");
    let current = dir.path().join("current");
    let state = dir.path().join("state");
    fs::create_dir_all(&state).unwrap();
    let receipt = state.join("hub-pin.json");
    fs::write(&receipt, serde_json::json!({"slot": slot}).to_string()).unwrap();
    std::os::unix::fs::symlink(&slot, &current).unwrap();

    let advanced = advance_managed_hub_pin_after_check(&current, &state, &installed, || {
        fs::remove_file(&current).unwrap();
        std::os::unix::fs::symlink(&rolled_back, &current).unwrap();
        fs::remove_file(&receipt).unwrap();
    })
    .unwrap();

    assert!(!advanced);
    assert_eq!(fs::read_link(&current).unwrap(), rolled_back);
}

#[test]
fn systemd_service_binary_reads_the_absolute_exec_start_path() {
    let temp = tempfile::tempdir().unwrap();
    let unit = temp.path().join("cas-hub.service");
    fs::write(
        &unit,
        "[Service]\nExecStart=/opt/cas/bin/cas hub serve --bind 127.0.0.1\n",
    )
    .unwrap();

    assert_eq!(
        systemd_service_binary(&unit).unwrap(),
        PathBuf::from("/opt/cas/bin/cas")
    );
}

#[test]
fn service_arguments_keep_tailscale_optional_and_loopback_fixed() {
    assert_eq!(
        service_args(Path::new("/opt/cas/bin/cas"), false, 443),
        vec![
            "/opt/cas/bin/cas",
            "hub",
            "serve",
            "--bind",
            "127.0.0.1",
            "--port",
            "4173",
            "--launched-by",
            "service",
            "--no-tailscale-serve"
        ]
    );
}

#[test]
fn service_arguments_with_default_host_policy_request_tailscale_serve() {
    let default_policy = crate::config::Config::default()
        .get("hub.tailscale_serve")
        .expect("registered host publication key")
        .parse::<bool>()
        .expect("boolean host publication policy");
    // pin: An unset host publication policy must emit the Serve-on form;
    // explicit off must emit --no-tailscale-serve so the child stays off.
    assert_eq!(
        service_args(Path::new("/opt/cas/bin/cas"), default_policy, 443),
        vec![
            "/opt/cas/bin/cas", "hub", "serve", "--bind", "127.0.0.1",
            "--port", "4173", "--launched-by", "service",
            "--tailscale-serve", "--tailscale-serve-port", "443"
        ]
    );
}

#[test]
fn inactive_detached_warning_only_flags_a_bypassed_service() {
    assert_eq!(
        inactive_detached_warning_for(true, Some(false), true, Some("update")),
        Some(INACTIVE_DETACHED_HUB_WARNING)
    );
    assert_eq!(
        inactive_detached_warning_for(true, Some(false), true, Some("cli")),
        Some(INACTIVE_DETACHED_HUB_WARNING)
    );
    assert_eq!(
        inactive_detached_warning_for(true, Some(false), true, Some("service")),
        None
    );
    assert_eq!(
        inactive_detached_warning_for(true, Some(true), true, Some("update")),
        None
    );
    assert_eq!(
        inactive_detached_warning_for(false, Some(false), true, Some("update")),
        None
    );
    // cas-621ec: an inactive service with no hub at all is the state a
    // SIGPIPE-killed service left behind; it is reported, not skipped.
    assert_eq!(
        inactive_detached_warning_for(true, Some(false), false, Some("update")),
        Some(INACTIVE_SERVICE_NO_HUB_ERROR)
    );
    assert_eq!(
        inactive_detached_warning_for(true, Some(false), false, None),
        Some(INACTIVE_SERVICE_NO_HUB_ERROR)
    );
    assert_eq!(
        inactive_detached_warning_for(false, Some(false), false, None),
        None
    );
    assert_eq!(
        inactive_detached_warning_for(true, Some(true), false, None),
        None
    );
    assert_eq!(inactive_detached_warning_for(true, None, false, None), None);
}

#[test]
fn inactive_service_findings_name_the_exact_fix_command() {
    for finding in [INACTIVE_DETACHED_HUB_WARNING, INACTIVE_SERVICE_NO_HUB_ERROR] {
        assert!(
            finding.starts_with("service installed but inactive"),
            "{finding}"
        );
        assert!(finding.contains("Fix: run `cas hub restart`"), "{finding}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn installed_systemd_unit_owns_restart_and_receives_the_new_record() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use crate::bounded_process::Command;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let fixture = tempfile::tempdir().unwrap();
    let bin = fixture.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let systemctl = bin.join("systemctl");
    crate::test_paths::warm_stub(
        &systemctl,
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$CAS_SYSTEMCTL_LOG"
if [ "$1" = "--user" ] && [ "$2" = "--version" ]; then
  exit 0
fi
if [ "$1" = "--user" ] && [ "$2" = "is-active" ]; then
  exit 0
fi
if [ "$1" = "--user" ] && [ "$2" = "restart" ] && [ "$3" = "cas-hub.service" ]; then
  cp "$CAS_NEW_RECORD" "$CAS_HUB_ROOT/process.json"
  cp "$CAS_NEW_LOCK" "$CAS_HUB_ROOT/hub.lock"
  exit 0
fi
exit 1
"#,
    );
    env.set(SYSTEMCTL_PATH_ENV, &systemctl);

    let log = fixture.path().join("systemctl.log");
    env.set("CAS_SYSTEMCTL_LOG", &log);

    let hub_root = env.home().join(".cas/hub");
    crate::hub::ensure_private_dir(&hub_root).unwrap();
    let service_path = env.home().join(".config/systemd/user/cas-hub.service");
    write_service_file(
        &service_path,
        &systemd_unit(Path::new("/opt/cas/bin/cas"), false, 443),
    )
    .unwrap();

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    // Accept with a deadline: when restart fails before probing health,
    // the test must fail, not hang on join.
    listener.set_nonblocking(true).unwrap();
    let health = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(error) => panic!("health listener failed: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        let mut request = [0; 1024];
        let _ = stream.read(&mut request);
        let body = br#"{"schema_version":1,"ready":true}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            std::str::from_utf8(body).unwrap()
        )
        .unwrap();
    });
    let mut service_process = Command::new("sleep").arg("30").spawn().unwrap();
    let new_record = HubProcessRecord {
        pid: service_process.id(),
        sid: None,
        pgid: None,
        bind: "127.0.0.1".into(),
        port,
        version: env!("CARGO_PKG_VERSION").into(),
        started_at: "2026-09-21T15:30:00Z".into(),
        cgroup: None,
        launched_by: Some("service".into()),
        launched_at: Some("2026-09-21T15:30:00Z".into()),
        public_url: None,
        tailscale_serve_port: None,
        tailscale_cli: None,
        tailscale_serve_target: None,
        transport_warning: None,
        nofile_limit: None,
        kernel_assigned_port: false,
    };
    let new_record_path = fixture.path().join("new-process.json");
    fs::write(&new_record_path, serde_json::to_vec(&new_record).unwrap()).unwrap();
    let new_lock_path = fixture.path().join("new-hub.lock");
    fs::write(
        &new_lock_path,
        serde_json::json!({
            "pid": service_process.id(),
            "acquired_at": "2026-09-21T15:30:00Z",
            "phase": "running"
        })
        .to_string(),
    )
    .unwrap();
    env.set("CAS_HUB_ROOT", &hub_root);
    env.set("CAS_NEW_RECORD", &new_record_path);
    env.set("CAS_NEW_LOCK", &new_lock_path);

    // cas-24bd: this test was SIGTERMed on any host running a real hub.
    // The stub reported the unit inactive, so restart took the detached-
    // hub takeover path; the old record (this test's own PID, on
    // DEFAULT_HUB_PORT) read as live because the real hub answered its
    // health probe, and the takeover signalled the test. The stubbed unit
    // is now active, and the old hub is a disposable child…
    let old_hub = Command::new("sleep").arg("30").spawn().unwrap();
    let old_hub_pid = old_hub.id();
    let old_hub_reaper = std::thread::spawn(move || {
        let mut old_hub = old_hub;
        let _ = old_hub.wait();
    });
    // …on a port nothing answers: DEFAULT_HUB_PORT is the real hub on a
    // factory host, whose health reply made this record read as live.
    let dead_port = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let old_record = HubProcessRecord {
        pid: old_hub_pid,
        sid: None,
        pgid: None,
        bind: "127.0.0.1".into(),
        port: dead_port,
        version: "3.26.0".into(),
        started_at: "2026-09-21T15:29:00Z".into(),
        cgroup: None,
        launched_by: Some("service".into()),
        launched_at: Some("2026-09-21T15:29:00Z".into()),
        public_url: None,
        tailscale_serve_port: None,
        tailscale_cli: None,
        tailscale_serve_target: None,
        transport_warning: None,
        nofile_limit: None,
        kernel_assigned_port: false,
    };
    fs::write(
        hub_root.join("process.json"),
        serde_json::to_vec(&old_record).unwrap(),
    )
    .unwrap();

    let cli = Cli {
        json: false,
        full: false,
        verbose: false,
        command: None,
    };
    let handled = restart_supervised(&cli, false, DEFAULT_HUB_PORT);
    service_process.kill().unwrap();
    let _ = service_process.wait();
    // Whether or not restart stopped it, the old hub must not outlive the test.
    let _ = Command::new("kill").arg(old_hub_pid.to_string()).status();
    old_hub_reaper.join().unwrap();
    health.join().unwrap();

    assert!(handled.unwrap(), "installed service must handle restart");
    let manager_log = fs::read_to_string(log).unwrap();
    assert!(manager_log.lines().any(|line| line == "--user --version"));
    assert!(
        manager_log
            .lines()
            .any(|line| line == "--user restart cas-hub.service"),
        "manager log: {manager_log}"
    );
    assert!(
        !manager_log.contains("hub serve"),
        "manager log: {manager_log}"
    );
    assert_eq!(
        HubRuntimePaths::new(&hub_root)
            .read_process_record()
            .unwrap()
            .launched_by
            .as_deref(),
        Some("service")
    );
}

#[cfg(unix)]
#[test]
fn definition_install_and_uninstall_preserve_private_hub_state() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let home = tempfile::tempdir().unwrap();
    let home = home.path().canonicalize().unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let hub = home.join(".cas/hub");
    crate::hub::ensure_private_dir(&hub).unwrap();
    let identity = hub.join("identity.json");
    let auth = hub.join("auth.json");
    fs::write(&identity, "identity-kept").unwrap();
    fs::write(&auth, "auth-kept").unwrap();
    fs::set_permissions(&identity, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&auth, fs::Permissions::from_mode(0o600)).unwrap();

    let definition = home.join("Library/LaunchAgents/cas-test.plist");
    write_service_file(
        &definition,
        &launchd_plist(
            Path::new("/opt/cas/bin/cas"),
            Path::new("/Users/test/.cas/hub/hub.log"),
            true,
            443,
        ),
    )
    .unwrap();
    // A repeat install replaces only its own definition, including a
    // changed Serve choice, and never touches the hub state directory.
    write_service_file(
        &definition,
        &launchd_plist(
            Path::new("/opt/cas/bin/cas"),
            Path::new("/Users/test/.cas/hub/hub.log"),
            false,
            443,
        ),
    )
    .unwrap();
    fs::remove_file(&definition).unwrap();

    assert_eq!(fs::read_to_string(&identity).unwrap(), "identity-kept");
    assert_eq!(fs::read_to_string(&auth).unwrap(), "auth-kept");
    assert_eq!(fs::metadata(&hub).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&auth).unwrap().mode() & 0o777, 0o600);
    assert!(!definition.exists());
}

#[test]
fn launchd_load_does_not_kickstart_the_job_bootstrap_just_started_cas_17f8() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let fixture = tempfile::tempdir().unwrap();
    let launchctl = fixture.path().join("launchctl");
    let log = fixture.path().join("launchctl.log");
    crate::test_paths::warm_stub(
        &launchctl,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$CAS_MANAGER_LOG\"\n",
    );
    env.set(LAUNCHCTL_PATH_ENV, &launchctl);
    env.set("CAS_MANAGER_LOG", &log);

    launchd_load("gui/501", Path::new("/tmp/hub.plist")).unwrap();

    // bootstrap starts the job (RunAtLoad). The old `kickstart -k` after
    // it killed that job and cost a 10 s launchd throttle.
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        "bootstrap gui/501 /tmp/hub.plist\n"
    );
}

#[test]
fn dry_run_preview_is_explicit_and_contains_no_manager_side_effect() {
    let actions = systemd_preview_actions();
    assert_eq!(actions[0], "loginctl enable-linger $USER");
    assert!(actions[2].contains("enable --now cas-hub.service"));
    assert!(
        launchd_preview_actions(Path::new("/tmp/cas-hub.plist"))
            .iter()
            .any(|action| action.contains("bootstrap gui/$UID"))
    );
}
