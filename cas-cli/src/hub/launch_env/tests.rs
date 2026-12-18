use super::*;
use cas_mux::SupervisorCli;
#[cfg(target_os = "linux")]
use crate::bounded_process::Command;

#[cfg(target_os = "linux")]
#[test]
fn launch_catalog_recommends_without_opening_provider_credentials() {
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    use crate::accounts::Provider;
    if std::env::var_os("CAS_TEST_CATALOG_AUDIT_CHILD").is_some() {
        let home = dirs::home_dir().unwrap();
        for cli in [SupervisorCli::Claude, SupervisorCli::Codex] {
            let rows = profiles_for_project(cli, None).unwrap();
            let chosen = rows.iter().find(|row| row.name == "chosen").unwrap();
            assert!(chosen.logged_in && chosen.recommendation.is_some(), "{cli:?}: {rows:?}");
            assert!(resolve(cli, Some("chosen")).is_ok());
        }
        let accounts = crate::account_registry::collect_for(Provider::Codex, &home, false).unwrap();
        let account = accounts.iter().find(|account| account.name == "chosen").unwrap();
        assert_eq!(account.plan.as_deref(), Some("pro"), "retain native rollout plan metadata");
        assert!(account.email.is_none() && account.identity.is_none(), "secret-only identity stays unknown");
        let catalog = serde_json::to_value(crate::hub::catalog(&home, &Default::default()).unwrap()).unwrap();
        let displayed = catalog["accounts"].as_array().unwrap().iter().find(|row| row["key"] == "codex:chosen").unwrap();
        assert_eq!(displayed["display_name"], "chosen", "Accounts must retain the alias when credential-free Codex identity is unknown");
        assert_eq!(displayed["location"], format!("~/{}chosen", Provider::Codex.prefix()), "Accounts say where a profile lives, home-relative only");
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().to_owned();
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = std::env::join_paths([bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap();
    let shell = bin.join("private-shell");
    std::fs::write(&shell, "#!/bin/sh\nprintf '__CAS_PATH_BEGIN__%s__CAS_PATH_END__' \"$PATH\"\n").unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    for (name, args, output) in [
        ("claude", "auth status --json", r#"{"loggedIn":true}"#),
        ("codex", "login status", "Logged in using ChatGPT"),
    ] {
        let path = bin.join(name);
        std::fs::write(&path, format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.316 (Claude Code)'; exit 0; fi\n[ \"$*\" = '{args}' ] || exit 71\nprintf '%s' '{output}'\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let now = chrono::Utc::now();
    let reset = now + chrono::Duration::days(2);
    let mut forbidden = Vec::new();
    for provider in Provider::ALL {
        let folder = home.join(format!("{}chosen", provider.prefix()));
        std::fs::create_dir_all(&folder).unwrap();
        let credential = folder.join(provider.credentials());
        std::fs::write(&credential, r#"{"tokens":{"account_id":"secret-only-id","id_token":"fixture.not-a-real-token.signature"}}"#).unwrap();
        forbidden.push(credential);
        if provider == Provider::Claude {
            std::fs::write(folder.join(".claude.json"), r#"{"oauthAccount":{"emailAddress":"public@example.test","accountUuid":"public-id","organizationUuid":"public-org"}}"#).unwrap();
            let identity = crate::account_registry::AccountIdentity {
                account_id: Some("public-id".into()), workspace_id: Some("public-org".into()), email: None,
            };
            std::fs::write(folder.join(".cas-claude-usage.json"), serde_json::json!({
                "identity": serde_json::to_string(&identity).unwrap(), "observed_at": now,
                "windows": [{"name":"weekly", "used_percent":20.0,"reset_at":reset.to_rfc3339(),"spend_dollars":null}],
            }).to_string()).unwrap();
        } else {
            std::fs::create_dir(folder.join("sessions")).unwrap();
            std::fs::write(folder.join("sessions/usage.jsonl"), serde_json::json!({
                "timestamp": now, "payload":{"rate_limits":{"plan_type":"pro",
                    "primary":{"used_percent":20.0,"window_minutes":10080,"resets_at":reset.timestamp()}}},
            }).to_string()).unwrap();
        }
    }
    // Watch actual file opens, not a mock of registry metadata. The private
    // official-CLI doubles above never inspect any credential path.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    assert!(fd >= 0);
    let mut watch = unsafe { std::fs::File::from_raw_fd(fd) };
    for path in &forbidden {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert!(unsafe { libc::inotify_add_watch(watch.as_raw_fd(), path.as_ptr(), libc::IN_OPEN) } >= 0);
    }
    // Run the real entry path in a child with a private PATH; lib tests
    // never mutate process-global PATH even through an environment guard.
    let module = module_path!().split_once("::").unwrap().1;
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("{module}::launch_catalog_recommends_without_opening_provider_credentials"), "--nocapture"])
        .current_dir(&home).env("HOME", &home).env("XDG_CONFIG_HOME", home.join(".config"))
        .env("SHELL", &shell).env("PATH", &path).env("CAS_TEST_CATALOG_AUDIT_CHILD", "1")
        .env("CAS_TEST_HUB_PATH", &path)
        .env_remove("CAS_ROOT").env_remove("CLAUDE_CONFIG_DIR").env_remove("CODEX_HOME")
        .output().unwrap();
    let mut events = [0u8; 4096];
    let opened = match watch.read(&mut events) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => 0,
        Err(error) => panic!("cannot audit credential opens: {error}"),
    };
    assert_eq!(opened, 0, "catalog/readiness must not open provider credential files");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn configured_profile_beats_ambient_and_main() {
    assert_eq!(
        choose_profile_name(None, Some("daniel@petrastella.io"), Some("other")),
        "daniel@petrastella.io"
    );
    assert_eq!(choose_profile_name(None, None, Some("other")), "other");
    assert_eq!(choose_profile_name(None, None, None), "main");
    // This case pins the soonest-reset policy's exclusion reasons.
    let soonest = crate::config::AccountsConfig { selection: crate::config::AccountSelection::SoonestReset, ..Default::default() };
    for (provider, cli) in [(crate::accounts::Provider::Claude, SupervisorCli::Claude), (crate::accounts::Provider::Codex, SupervisorCli::Codex)] {
        let mut accounts = vec![crate::account_selection::tests::row(provider, "chosen", 6, 59.0, 20.0)];
        accounts[0].usage_observed_at = Some("2026-10-27T09:00:00Z".parse().unwrap());
        if provider == crate::accounts::Provider::Claude { accounts[0].windows.push(crate::account_registry::UsageWindow { name: "extra usage".into(), used_percent: None, resets_at: None }); }
        let mut rows = vec![LaunchProfile { name: "chosen".into(), logged_in: true, is_default: false, recommendation: None, usage: None, windows: Vec::new(), usage_observed_at: None, usage_source: None, usage_last_read_at: None, exclusion: None }];
        mark_recommendation(&Default::default(), &mut rows, &accounts, provider, "2026-10-27T12:00:00Z".parse().unwrap(), &soonest);
        assert_eq!(rows[0].recommendation.as_deref(), Some("resets Tue 2:00 PM ET (in 6h), 41% left"), "{cli:?}");
        assert_eq!(rows[0].windows, accounts[0].windows);
        assert_eq!(rows[0].usage_observed_at, accounts[0].usage_observed_at);
        for name in ["5h", "weekly"] {
            assert!(rows[0].usage.as_ref().unwrap().contains(name));
        }
        assert_eq!(rows[0].usage.as_ref().unwrap().matches("(in ").count(), 2);
        assert!(!rows[0].usage.as_ref().unwrap().contains("extra usage"));
        if provider == crate::accounts::Provider::Claude {
            assert!(rows[0].usage.as_ref().unwrap().contains("as of 5:00 AM ET"), "{:?}", rows[0].usage);
        } else {
            assert!(!rows[0].usage.as_ref().unwrap().contains("as of"));
        }
        let mut idle_accounts = accounts.clone();
        idle_accounts[0].windows.remove(0);
        idle_accounts[0].windows[0].used_percent = Some(10.0);
        let later = crate::account_selection::tests::row(provider, "later", 60, 0.0, 0.0);
        let mut duplicate = idle_accounts[0].clone();
        duplicate.name = "duplicate".into();
        duplicate.folder = "/fixture/duplicate".into();
        duplicate.flags.duplicate_of = Some(idle_accounts[0].folder.clone());
        idle_accounts.extend([later, duplicate]);
        rows.extend(["later", "duplicate"].map(|name| LaunchProfile { name: name.into(), logged_in: true, is_default: false, recommendation: None, usage: None, windows: Vec::new(), usage_observed_at: None, usage_source: None, usage_last_read_at: None, exclusion: None }));
        mark_recommendation(&Default::default(), &mut rows, &idle_accounts, provider, "2026-10-27T12:00:00Z".parse().unwrap(), &soonest);
        assert_eq!(rows[0].recommendation.as_deref(), Some("resets Tue 2:00 PM ET (in 6h), 90% left"));
        assert_eq!(rows[1].exclusion.as_deref(), Some("resets later than chosen; resets Thu Oct 29 8:00 PM ET (in 2d 12h)"));
        assert_eq!(rows[2].exclusion.as_deref(), Some("duplicate of chosen"));
        assert!(rows[1].logged_in && rows[2].logged_in, "exclusions stay manually selectable");
        let mut unknown_reset_accounts = accounts.clone();
        unknown_reset_accounts[0].windows[1].resets_at = None;
        unknown_reset_accounts.push(crate::account_selection::tests::row(provider, "later", 60, 70.0, 20.0));
        mark_recommendation(&Default::default(), &mut rows, &unknown_reset_accounts, provider, "2026-10-27T12:00:00Z".parse().unwrap(), &soonest);
        assert_eq!(rows[0].exclusion.as_deref(), Some("weekly reset unknown; known resets first"));
        unknown_reset_accounts[1].flags.disabled = true;
        mark_recommendation(&Default::default(), &mut rows, &unknown_reset_accounts, provider, "2026-10-27T12:00:00Z".parse().unwrap(), &soonest);
        assert_eq!(rows[0].recommendation.as_deref(), Some("weekly reset unknown, 41% left"));

        assert_eq!(choose_profile_name(Some("other"), None, Some("chosen")), "other");
        // Commander uses the selected project's threshold, not only the global one.
        let project = tempfile::tempdir().unwrap();
        std::fs::write(
            project.path().join("config.toml"),
            "[accounts]\nthreshold = 10\n",
        )
        .unwrap();
        mark_recommendation(
            &Default::default(),
            &mut rows,
            &accounts,
            provider,
            "2026-10-27T12:00:00Z".parse().unwrap(),
            &crate::account_selection::load_policy(Some(project.path())),
        );
        assert!(rows[0].recommendation.is_none());
        assert!(
            rows[0]
                .exclusion
                .as_deref()
                .unwrap()
                .contains("threshold 10%")
        );
    }
}

#[cfg(unix)]
#[test]
fn missing_implicit_main_is_actionable_but_explicit_names_still_refuse() {
    use crate::accounts::Provider;
    use std::os::unix::fs::PermissionsExt;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    env.set("CAS_TEST_HUB_PATH", &bin);
    env.remove("CLAUDE_CONFIG_DIR");
    env.remove("CODEX_HOME");
    for (account_provider, cli) in [(Provider::Claude, SupervisorCli::Claude), (Provider::Codex, SupervisorCli::Codex)] {
        let provider = account_provider.name();
        let executable = bin.join(provider);
        std::fs::write(&executable, "#!/bin/sh\n[ \"$1\" != --version ] || echo '2.1.316 (Claude Code)'\nexit 0\n").unwrap();
        std::fs::set_permissions(executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(resolve(cli, None), Err(LaunchError::ProfileMissing { path, .. }) if path == home.join(format!(".{provider}"))));
        for selector in ["main", "typo"] {
            let refusal = crate::account_registry::resolve_existing(account_provider, &home, selector).unwrap_err();
            let Err(LaunchError::ProbeFailed { cli: refused, detail }) = resolve(cli, Some(selector)) else {
                panic!("expected an explicit profile refusal");
            };
            assert_eq!(refused, provider);
            assert_eq!(detail, refusal.to_string());
            let words: Vec<_> = detail.split_whitespace().collect();
            assert!(words.ends_with(&["cas", provider, "login", selector]));
        }
        assert!(!home.join(format!(".{provider}")).exists());
        assert!(!home.join(format!(".{provider}-typo")).exists());
    }
}

#[test]
fn a_gateway_carried_supervisor_needs_no_sign_in_but_direct_does_cas_8604() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    crate::test_paths::warm_stub(&bin.join("codex"), "#!/bin/sh\necho 'Not logged in'\nexit 1\n");
    crate::test_paths::warm_stub(&bin.join("claude"), "#!/bin/sh\n[ \"$1\" != --version ] || echo '2.1.316 (Claude Code)'\necho '{\"loggedIn\":false}'\nexit 0\n");
    env.set("CAS_TEST_HUB_PATH", &bin);
    let routed = |environment: &LaunchEnvironment| {
        environment.set.iter().any(|(key, value)| key == cas_mux::gateway::ROUTE_ENV && value == "gateway")
    };
    assert!(routed(&resolve_for_launch(SupervisorCli::Codex, None, None, true).unwrap()));
    assert!(routed(&resolve_for_launch(SupervisorCli::Claude, None, None, true).unwrap()));
    std::fs::create_dir_all(home.join(format!("{}w@x.com", crate::accounts::Provider::Codex.prefix()))).unwrap();
    assert!(matches!(
        resolve_for_launch(SupervisorCli::Codex, Some("w@x.com"), None, false),
        Err(LaunchError::NotLoggedIn { .. })
    ));
    assert!(routed(&resolve_for_launch(SupervisorCli::Codex, Some("w@x.com"), None, true).unwrap()));
}
