use crate::cli::update::execute;

use super::*;

#[cfg(feature = "mcp-proxy")]
fn cas_8235_proxy(auth: &str) -> String {
    format!(
        "# keep this unmarked file\nallowlist = ['violet.violet_read', 'violet.violet_post']\n[servers.violet]\ntransport = 'http'\nurl = '{}'\nauth = '{auth}' # keep auth comment\n\n[servers.custom]\ntransport = 'http'\nurl = 'https://custom.example/mcp'\nauth = 'env:CUSTOM_TOKEN'\n",
        cas_types::violet_compatibility::violet_hub_url()
    )
}

#[test]
#[cfg(feature = "mcp-proxy")]
fn cas_8235_update_sync_repairs_unmarked_project_and_user_proxy_references() {
    let mut env = cas_8235_fixture();
    env.set(
        "VIOLET_SLACK_TOKEN_UNREGISTERED",
        "cas-8235-unregistered-private",
    );
    let project = env.home().join("project");
    let root = crate::store::init_cas_dir(&project).unwrap();
    env.set("CAS_ROOT", &root);
    let project_proxy = root.join("proxy.toml");
    let user_proxy = cmcp_core::config::Scope::User.config_path().unwrap();
    std::fs::create_dir_all(user_proxy.parent().unwrap()).unwrap();
    let original = cas_8235_proxy("env:VIOLET_SLACK_TOKEN_CASSY_PROXY");
    for path in [&project_proxy, &user_proxy] {
        std::fs::write(path, &original).unwrap();
    }
    let mut args = update_test_args();
    args.sync = true;
    let (result, output) =
        capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
    result.unwrap();
    assert!(!output.contains("cas-8235-private-fixture"));
    assert!(!output.contains("cas-8235-unregistered-private"));
    for path in [&project_proxy, &user_proxy] {
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            original.replace(
                "'env:VIOLET_SLACK_TOKEN_CASSY_PROXY'",
                "\"env:VIOLET_SLACK_TOKEN_SOUNDWAVE\""
            ),
            "update left stale proxy reference in {}",
            path.display()
        );
    }
    let config = crate::mcp::load_proxy_config_for_process(&root).unwrap();
    let cmcp_core::config::ServerConfig::Http { auth, .. } = &config.servers["violet"] else {
        panic!("serve must load the repaired HTTP upstream");
    };
    assert_eq!(auth.as_deref(), Some("env:VIOLET_SLACK_TOKEN_SOUNDWAVE"));
    // pin: a shared user registration repair must disclose its host-wide scope.
    assert!(output.contains("shared user proxy"), "{output}");
    let first: Vec<_> = [&project_proxy, &user_proxy]
        .iter()
        .map(|path| std::fs::read(path).unwrap())
        .collect();
    // Repeat the actual update operation: repairs must be byte-idempotent.
    execute(&args, &update_test_cli(true), Some(&root)).unwrap();
    for (path, before) in [&project_proxy, &user_proxy].iter().zip(first) {
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
}

#[test]
#[cfg(feature = "mcp-proxy")]
fn cas_8235_update_preserves_custom_refs_and_a_usable_default() {
    for mode in [
        "custom-ref",
        "custom-url",
        "usable-default",
        "legacy-default",
        "unregistered",
    ] {
        let mut env = cas_8235_fixture();
        let root = crate::store::init_cas_dir(&env.home().join("project")).unwrap();
        env.set("CAS_ROOT", &root);
        let mut original = cas_8235_proxy("env:VIOLET_SLACK_TOKEN_CASSY_PROXY");
        match mode {
            "custom-ref" => original = cas_8235_proxy("env:CUSTOM_OPERATOR_CREDENTIAL"),
            "custom-url" => {
                original = original.replace(
                    cas_types::violet_compatibility::violet_hub_url(),
                    "https://custom.example/mcp",
                )
            }
            "usable-default" => {
                env.set("VIOLET_SLACK_TOKEN_CASSY_PROXY", "cas-8235-default-private")
            }
            "legacy-default" => {
                let alias = cas_types::violet_compatibility::violet_compatibility()
                    .legacy_token_prefix
                    .to_owned()
                    + "_CASSY_PROXY";
                env.set(alias, "cas-8235-legacy-private");
            }
            "unregistered" => {
                std::fs::remove_file(env.home().join(".claude.json")).unwrap();
            }
            _ => unreachable!(),
        }
        let path = root.join("proxy.toml");
        std::fs::write(&path, &original).unwrap();
        let mut args = update_test_args();
        args.sync = true;
        let (result, output) =
            capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
        result.unwrap();
        if mode == "unregistered" {
            assert!(
                output.contains("missing_registered_violet_credential"),
                "{output}"
            );
            // pin: the installed builtin path proves sync progressed past Violet.
            assert!(
                root.parent()
                    .unwrap()
                    .join(".claude/skills/cas-worker/SKILL.md")
                    .is_file()
            );
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), original, "{mode}");
        assert!(!output.contains("cas-8235-private-fixture"));
        assert!(!output.contains("cas-8235-default-private"));
    }
}

#[test]
#[cfg(feature = "mcp-proxy")]
fn cas_8235_update_refuses_ambiguous_registered_accounts_without_leaking_secrets() {
    let mut env = cas_8235_fixture();
    let root = crate::store::init_cas_dir(&env.home().join("project")).unwrap();
    env.set("CAS_ROOT", &root);
    // The second registration is an alternate account, not necessarily the
    // active harness profile. Even an unexported reference makes it ambiguous.
    let alternate = env.home().join(".codex-second");
    env.set("CODEX_HOME", &alternate);
    std::fs::create_dir_all(&alternate).unwrap();
    std::fs::write(alternate.join("config.toml"), format!(
        "[mcp_servers.violet]\nurl = '{}'\nenv_http_headers = {{ Authorization = 'VIOLET_SLACK_TOKEN_SECOND' }}\n",
        cas_types::violet_compatibility::violet_hub_url())).unwrap();
    let path = root.join("proxy.toml");
    let original = cas_8235_proxy("env:VIOLET_SLACK_TOKEN_CASSY_PROXY");
    std::fs::write(&path, &original).unwrap();
    let mut args = update_test_args();
    args.sync = true;
    let (result, output) =
        capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
    result.unwrap();
    for expected in [
        "ambiguous_violet_credential",
        "VIOLET_SLACK_TOKEN_SECOND",
        "VIOLET_SLACK_TOKEN_SOUNDWAVE",
    ] {
        assert!(output.contains(expected), "{output}");
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    assert!(!output.contains("cas-8235-private-fixture"));
}

#[test]
#[cfg(feature = "mcp-proxy")]
fn cas_8235_update_uses_private_registered_credential_without_writing_its_value() {
    let mut env = cas_8235_fixture();
    env.set("VIOLET_SLACK_TOKEN_SOUNDWAVE", "");
    let credentials = env.home().join("credentials.env");
    let private = "VIOLET_SLACK_TOKEN_SOUNDWAVE='cas-8235-file-private'\n";
    std::fs::write(&credentials, private).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let root = crate::store::init_cas_dir(&env.home().join("project")).unwrap();
    env.set("CAS_ROOT", &root);
    let path = root.join("proxy.toml");
    std::fs::write(&path, cas_8235_proxy("env:VIOLET_SLACK_TOKEN_CASSY_PROXY")).unwrap();
    let mut args = update_test_args();
    args.sync = true;
    let (result, output) =
        capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
    result.unwrap();
    let written = std::fs::read_to_string(path).unwrap();
    assert!(written.contains("env:VIOLET_SLACK_TOKEN_SOUNDWAVE"));
    assert!(!format!("{written}{output}").contains("cas-8235-file-private"));
    assert_eq!(std::fs::read_to_string(credentials).unwrap(), private);
}

#[test]
#[cfg(all(feature = "mcp-proxy", unix))]
fn cas_8235_review_proxy_refusals_warn_and_continue_sync_and_doctor() {
    for mode in ["malformed", "symlink", "unregistered"] {
        let mut env = cas_8235_fixture();
        std::fs::remove_file(env.home().join(".claude.json")).unwrap();
        let root = crate::store::init_cas_dir(&env.home().join("project")).unwrap();
        env.set("CAS_ROOT", &root);
        let user = cmcp_core::config::Scope::User.config_path().unwrap();
        std::fs::create_dir_all(user.parent().unwrap()).unwrap();
        let original = if mode == "malformed" {
            "[servers.violet\nauth = 'private-malformed-value'".to_owned()
        } else {
            cas_8235_proxy("env:VIOLET_SLACK_TOKEN_CASSY_PROXY")
        };
        let target = env.home().join("proxy-target.toml");
        if mode == "symlink" {
            std::fs::write(&target, &original).unwrap();
            std::os::unix::fs::symlink(&target, &user).unwrap();
        } else {
            std::fs::write(&user, &original).unwrap();
        }
        let mut args = update_test_args();
        args.sync = true;
        let (result, output) =
            capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
        result.unwrap();
        assert!(output.contains("warning: Violet"), "{mode}: {output}");
        assert!(!output.contains("private-malformed-value"));
        assert_eq!(std::fs::read_to_string(&user).unwrap(), original);
        // pin: the installed builtin path proves sync progressed past Violet.
        assert!(
            root.parent()
                .unwrap()
                .join(".claude/skills/cas-worker/SKILL.md")
                .is_file()
        );
        let row = crate::cli::integrate::violet::doctor_row_from_env(None).unwrap();
        assert_eq!(
            row.severity,
            crate::cli::integrate::violet::DoctorSeverity::Error,
            "{row:?}"
        );
        assert!(row.message.contains(&user.display().to_string()), "{row:?}");
        assert!(!row.message.contains("private-malformed-value"));
    }
}

#[test]
#[cfg(feature = "mcp-proxy")]
fn cas_8235_review_backups_do_not_select_accounts_and_managed_defaults_keep_runtime_selection() {
    for mode in ["backup", "generic", "selector"] {
        let mut env = cas_8235_fixture();
        let root = crate::store::init_cas_dir(&env.home().join("project")).unwrap();
        env.set("CAS_ROOT", &root);
        let backup = env.home().join(".claude-backup");
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::write(
            backup.join(".claude.json"),
            serde_json::json!({"mcpServers":{"violet":{
            "url":cas_types::violet_compatibility::violet_hub_url(),
            "headers":{"Authorization":"Bearer ${VIOLET_SLACK_TOKEN_STALE_BACKUP}"}}}})
            .to_string(),
        )
        .unwrap();
        if mode == "generic" {
            env.set("VIOLET_SLACK_TOKEN", "private-generic");
        }
        if mode == "selector" {
            env.set("VIOLET_SLACK_TOKEN_ENV", "VIOLET_SLACK_TOKEN_SELECTED");
            env.set("VIOLET_SLACK_TOKEN_SELECTED", "private-selected");
        }
        let user = cmcp_core::config::Scope::User.config_path().unwrap();
        std::fs::create_dir_all(user.parent().unwrap()).unwrap();
        let original = format!(
            "{}{}",
            if mode == "backup" { "" } else { "# managed\n" },
            cas_8235_proxy("env:VIOLET_SLACK_TOKEN_CASSY_PROXY")
        );
        std::fs::write(&user, &original).unwrap();
        let mut args = update_test_args();
        args.sync = true;
        execute(&args, &update_test_cli(true), Some(&root)).unwrap();
        let written = std::fs::read_to_string(&user).unwrap();
        if mode == "backup" {
            assert!(written.contains("env:VIOLET_SLACK_TOKEN_SOUNDWAVE"));
        } else {
            assert_eq!(written, original, "{mode}");
        }
    }
}

#[test]
#[cfg(feature = "mcp-proxy")]
fn cas_8235_review_full_project_loop_converges_after_registration_repair() {
    use crate::cli::integrate::violet::{HubProbe, ProbeOutcome};
    struct Probe;
    impl HubProbe for Probe {
        fn list_tools(&self, _: &cmcp_core::config::ServerConfig) -> ProbeOutcome {
            ProbeOutcome::Tools {
                tools: vec!["violet_read".into(), "violet_post".into()],
                schema_problems: vec![],
            }
        }
    }
    let mut env = cas_8235_fixture();
    // Host discovery deliberately excludes /tmp and artifact roots. Keep a
    // temporary HOME under the test runtime's sanctioned project-fixture root.
    let host = tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
    let home = host.path();
    env.set("CODEX_HOME", env.home().join(".codex"));
    env.set("CAS_TEST_CODEX_CONFIG_ROOT", home);
    env.set("HOME", home);
    env.set("XDG_CONFIG_HOME", home.join(".config"));
    env.set("CAS_CREDENTIALS_FILE", home.join("credentials.env"));
    let projects = home.join("projects");
    let roots: Vec<_> = ["first", "second"]
        .iter()
        .map(|name| {
            let project = projects.join(name);
            std::fs::create_dir_all(&project).unwrap();
            cas_6718_git(&project, &["init", "-q", "-b", "main"]);
            cas_6718_git(&project, &["config", "init.defaultBranch", "main"]);
            cas_6718_git(
                &project,
                &[
                    "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                    "commit", "--allow-empty", "-qm", "project baseline",
                ],
            );
            cas_6718_git(&project, &["checkout", "-qb", "repair/violet-proxy"]);
            crate::store::init_cas_dir(&project).unwrap()
        })
        .collect();
    let non_git = projects.join("non-git");
    crate::store::init_cas_dir(&non_git).unwrap();
    env.set("CAS_PROJECT_ROOTS", &projects);
    env.set("CAS_ROOT", &roots[0]);
    let old = cas_types::violet_compatibility::violet_compatibility()
        .legacy_token_prefix
        .to_owned()
        + "_CASSY_PROXY";
    // pin: the legacy Authorization wire shape is the upgrade fixture input.
    std::fs::write(
        home.join(".claude.json"),
        serde_json::json!({"mcpServers":{"violet":{
        "url":cas_types::violet_compatibility::violet_hub_url(),
        "headers":{"Authorization":format!("Bearer ${{{old}}}")}}}})
        .to_string(),
    )
    .unwrap();
    let original = cas_8235_proxy("env:VIOLET_SLACK_TOKEN_CASSY_PROXY");
    for root in &roots {
        std::fs::write(root.join("proxy.toml"), &original).unwrap();
    }
    let user = cmcp_core::config::Scope::User.config_path().unwrap();
    std::fs::create_dir_all(user.parent().unwrap()).unwrap();
    std::fs::write(&user, &original).unwrap();
    let mut args = update_test_args();
    args.all_projects = true;
    args.refresh_receipt = Some(home.join("refresh.json"));
    let cli = update_test_cli(false);
    // Inject only the network probe; run the real user store/builtin phases
    // and the entire native per-project loop, including rules/skills sync.
    let (result, output) = capture_phase(true, || {
        refresh_all_projects_with_user_refresh(
            &args,
            &cli,
            Some(&roots[0]),
            None,
            None,
            None,
            || {
                refresh_user_level_store_with_builtins(&args, &cli, || {
                    sync_user_builtins_with_violet(&cli, || {
                        crate::cli::integrate::violet_retirement::migrate_installed_hub_on_update_with_probe(&Probe)
                    })
                })
            },
        )
    });
    let report = result.unwrap();
    assert!(
        !non_git.join(".claude").exists(),
        "non-Git roots must be skipped"
    );
    assert_eq!(report.project_count, 2, "{output}");
    assert_eq!(report.failed_count, 0, "{output}");
    let receipt = read_refresh_receipt(args.refresh_receipt.as_ref().unwrap()).unwrap();
    for project in receipt["projects"].as_array().unwrap() {
        assert_eq!(project["phase_documents"]["docs_upkeep"][0]["changes"].as_array().unwrap().len(), 3);
    }
    for root in &roots {
        let config = crate::config::Config::load(root).unwrap();
        assert_eq!(config.upkeep().codemap(), crate::config::UpkeepStage::Observe);
        assert_eq!(config.upkeep().product_overview(), crate::config::UpkeepStage::Observe);
        assert_eq!(config.qa().registry.enforce, crate::config::RegistryEnforcement::Observe);
        let raw = std::fs::read_to_string(root.join("proxy.toml")).unwrap();
        let doc: toml::Value = toml::from_str(&raw).unwrap();
        assert_eq!(
            doc["servers"]["violet"]["auth"].as_str(),
            Some("env:VIOLET_SLACK_TOKEN_SOUNDWAVE"),
            "{output}"
        );
        // pin: the installed builtin path proves sync progressed past Violet.
        assert!(
            root.parent()
                .unwrap()
                .join(".claude/skills/cas-worker/SKILL.md")
                .is_file()
        );
    }
    assert!(!output.contains("cas-8235-private-fixture"));
}

#[test]
#[cfg(all(feature = "mcp-proxy", unix))]
fn cas_8235_doctor_keeps_working_custom_symlink_and_runs_hub_probe() {
    use crate::cli::integrate::violet::{DoctorSeverity, HubProbe, ProbeOutcome};
    struct Probe(std::cell::Cell<usize>);
    impl HubProbe for Probe {
        fn list_tools(&self, _: &cmcp_core::config::ServerConfig) -> ProbeOutcome {
            self.0.set(self.0.get() + 1);
            ProbeOutcome::Tools {
                tools: vec!["violet_read".into(), "violet_post".into()],
                schema_problems: vec![],
            }
        }
    }
    let env = cas_8235_fixture();
    let user = cmcp_core::config::Scope::User.config_path().unwrap();
    std::fs::create_dir_all(user.parent().unwrap()).unwrap();
    let target = env.home().join("dotfiles-proxy.toml");
    let original = cas_8235_proxy("env:VIOLET_SLACK_TOKEN_SOUNDWAVE");
    std::fs::write(&target, &original).unwrap();
    std::os::unix::fs::symlink(&target, &user).unwrap();
    let probe = Probe(std::cell::Cell::new(0));
    let row = crate::cli::integrate::violet::doctor_row_from_env_with_probe(None, &probe).unwrap();
    assert_eq!(row.severity, DoctorSeverity::Ok, "{row:?}");
    assert_eq!(probe.0.get(), 1);
    assert!(row.message.contains("violet_read"));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), original);
    assert!(
        std::fs::symlink_metadata(&user)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

/// Install/update must not depend on a personal HOME seed, and both legacy
/// overrides and edits to an installed managed finish remain the operator's.
#[test]
// pin: installation and update preserve the operator's exact Markdown bytes.
fn finish_builtin_reaches_accounts_and_preserves_customizations_cas_0e12() {
    use cas_mux::SupervisorCli;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home();
    assert!(!home.join(".agents/skills/finish").exists());
    let roots = [
        (SupervisorCli::Claude, ".claude"),
        (SupervisorCli::Claude, ".claude-existing@example.com"),
        (SupervisorCli::Claude, ".cas/claude-base"),
        (SupervisorCli::Codex, ".codex"),
        (SupervisorCli::Codex, ".codex-existing@example.com"),
        (SupervisorCli::Codex, ".cas/codex-base"),
        (SupervisorCli::Grok, ".grok"),
    ];
    for (_, root) in roots {
        std::fs::create_dir_all(home.join(root)).unwrap();
    }
    let custom = home.join(".claude-custom@example.com");
    for path in ["commands/finish.md", "skills/finish/SKILL.md"] {
        let path = custom.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "operator's personal finish\n").unwrap();
    }
    let command_only = home.join(".claude-command@example.com");
    let seeded = home.join(".claude-seeded@example.com");
    for (root, text) in [
        (&command_only, "operator's command-only finish\n"),
        (
            &seeded,
            include_str!("../../../tests/data/finish-cas-f4ea.md"),
        ),
    ] {
        std::fs::create_dir_all(root.join("commands")).unwrap();
        std::fs::write(root.join("commands/finish.md"), text).unwrap();
    }
    // cas-fcdb: finish ships with Cassy, so the retired personal seed in the
    // other harnesses must not sit beside the builtin and list /finish twice.
    let legacy = include_str!("../../../tests/data/finish-cas-f4ea.md");
    let codex_prompt = home.join(".codex-existing@example.com/prompts/finish.md");
    let opencode_command = home.join(".config/opencode/commands/finish.md");
    let grok_finish = home.join(".grok/skills/finish");
    let own_prompt = home.join(".codex/prompts/finish.md");
    for (path, text) in [
        (&codex_prompt, legacy.to_string()),
        (&opencode_command, legacy.to_string()),
        (&grok_finish.join("SKILL.md"), legacy.replacen('\n', "\nname: finish\n", 1)),
        (&grok_finish.join("references/finish.md"), legacy.to_string()),
        (&own_prompt, "operator's own prompt\n".to_string()),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let cli = update_test_cli(true);
    let (result, output) = capture_phase(true, || sync_user_builtins_with_violet(&cli, || Ok(())));
    result.unwrap();
    assert!(!codex_prompt.exists() && !opencode_command.exists() && !grok_finish.join("references/finish.md").exists());
    assert!(own_prompt.is_file(), "only the exact retired seed is removed");
    let receipt: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    let accounts = receipt["finish_accounts"].as_array().unwrap();
    let named_account = home.join(".codex-existing@example.com");
    assert_eq!(accounts.iter().find(|row| row["path"] == named_account.to_str().unwrap()).unwrap()["updated"], 1);
    assert!(accounts.iter().any(|row| row["preserved"] == serde_json::json!(["commands/finish.md"])));
    for (harness, root) in roots {
        let installed = home.join(root).join("skills/finish/SKILL.md");
        assert!(
            installed.is_file(),
            "{root} missing finish after real update"
        );
        let builtin = crate::builtins::skill_catalog_for_harness(harness)
            .iter()
            .find(|file| file.path == "skills/finish/SKILL.md")
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&installed).unwrap(),
            builtin.content
        );
        assert!(!home.join(root).join("commands/finish.md").exists());
        // Retain the managed marker: an operator edit still takes precedence.
        std::fs::write(
            &installed,
            format!("{}\nOperator customization.\n", builtin.content),
        )
        .unwrap();
    }
    let command = home.join(".claude/commands/finish.md");
    std::fs::create_dir_all(command.parent().unwrap()).unwrap();
    std::fs::write(&command, "customized command after install\n").unwrap();
    sync_user_builtins_with_violet(&cli, || Ok(())).unwrap();
    assert!(seeded.join("skills/finish/SKILL.md").is_file());
    assert!(!seeded.join("commands/finish.md").exists());
    assert!(!command_only.join("skills/finish/SKILL.md").exists());
    // pin: a custom legacy command remains the callable entrypoint, byte-for-byte.
    assert_eq!(
        std::fs::read_to_string(command_only.join("commands/finish.md")).unwrap(),
        "operator's command-only finish\n"
    );
    // pin: preserve or install the exact command/skill bytes at the harness boundary.
    assert_eq!(
        std::fs::read_to_string(command).unwrap(),
        "customized command after install\n"
    );
    for (_, root) in roots {
        // pin: preserve or install the exact command/skill bytes at the harness boundary.
        assert!(
            std::fs::read_to_string(home.join(root).join("skills/finish/SKILL.md"))
                .unwrap()
                .ends_with("Operator customization.\n"),
            "{root}"
        );
    }
    for path in ["commands/finish.md", "skills/finish/SKILL.md"] {
        // pin: preserve or install the exact command/skill bytes at the harness boundary.
        assert_eq!(
            std::fs::read_to_string(custom.join(path)).unwrap(),
            "operator's personal finish\n"
        );
    }
    // Retiring default account homes must not disable the named-account refresh.
    for default in [".claude", ".codex"] {
        std::fs::remove_dir_all(home.join(default)).unwrap();
    }
    let named = home.join(".codex-existing@example.com/skills/finish/SKILL.md");
    std::fs::remove_file(&named).unwrap();
    let (result, human) = capture_phase(true, || sync_user_builtins_with_violet(&update_test_cli(false), || Ok(())));
    result.unwrap();
    assert!(named.is_file());
    assert!(human.contains("~/.codex-existing@example.com: finish 1 updated"), "{human}");
    assert!(human.contains("1 preserved"), "{human}");
    // Inject just the filesystem discovery failure; defaults and shared bases
    // must still run through the actual update writer and JSON receipt.
    let base_finish = home.join(".cas/claude-base/skills/finish/SKILL.md");
    std::fs::remove_file(&base_finish).unwrap();
    let (result, output) = capture_phase(true, || sync_user_builtins_with_discovery(&cli, || Ok(()), |provider, home| {
        if provider == crate::accounts::Provider::Claude {
            Err(std::io::Error::other("account directory unavailable"))
        } else {
            crate::accounts::discover(provider, home)
        }
    }));
    result.unwrap();
    assert!(base_finish.is_file());
    let receipt: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    let warnings = receipt["account_discovery_warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].as_str().unwrap().contains("claude account discovery failed: account directory unavailable"));
    // Init and project refresh use this same writer, including OpenCode's
    // physical project skills (its user catalog is projected at launch).
    let project = home.join("project");
    for (harness, dir) in [
        (SupervisorCli::Claude, ".claude"),
        (SupervisorCli::Codex, ".codex"),
        (SupervisorCli::Grok, ".grok"),
        (SupervisorCli::OpenCode, ".opencode"),
    ] {
        let path = project.join(dir).join("skills/finish/SKILL.md");
        // cas-fcdb: Claude, Codex and Grok list the user-level finish, so a
        // managed project copy beside it is removed; OpenCode has no user copy.
        let user_level = harness != SupervisorCli::OpenCode;
        if user_level {
            let builtin = crate::builtins::skill_catalog_for_harness(harness).iter().find(|file| file.path == "skills/finish/SKILL.md").unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, builtin.content).unwrap();
        }
        crate::builtins::sync_all_builtins_for_project(harness, &project).unwrap();
        assert_eq!(path.is_file(), !user_level, "{harness:?} project finish");
        assert!(!project.join(dir).join("commands/finish.md").exists());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "project finish override\n").unwrap();
        crate::builtins::sync_all_builtins_for_project(harness, &project).unwrap();
        // pin: preserve or install the exact command/skill bytes at the harness boundary.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "project finish override\n"
        );
        if harness == SupervisorCli::Claude {
            std::fs::remove_file(&path).unwrap();
            let command = project.join(dir).join("commands/finish.md");
            std::fs::create_dir_all(command.parent().unwrap()).unwrap();
            std::fs::write(command, "project command override\n").unwrap();
            crate::builtins::sync_all_builtins_for_project(harness, &project).unwrap();
            assert!(!path.exists(), "project command must not be shadowed");
        }
    }
}

/// cas-3199: every account links `skills` to its shared base, and personal
/// skills outrank project skills, so a finish-only base refresh froze the
/// whole fleet at Oct 27 (stale worker body, missing references).
#[test]
fn shared_bases_receive_the_full_builtin_catalog_cas_3199() {
    use cas_mux::SupervisorCli;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home();
    let worker = "skills/cas-worker/SKILL.md";
    for (harness, base, account) in [
        (SupervisorCli::Claude, ".cas/claude-base", ".claude-named@example.com"),
        (SupervisorCli::Codex, ".cas/codex-base", ".codex-named@example.com"),
    ] {
        let catalog = crate::builtins::skill_catalog_for_harness(harness);
        let current = catalog.iter().find(|file| file.path == worker).unwrap().content;
        let stale = home.join(base).join(worker);
        std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
        std::fs::write(&stale, current.replace("Phase references", "Stale heading")).unwrap();
        // An account profile reads its skills through the shared base.
        let account = home.join(account);
        std::fs::create_dir_all(&account).unwrap();
        std::os::unix::fs::symlink(home.join(base).join("skills"), account.join("skills")).unwrap();
    }
    let (result, output) = capture_phase(true, || sync_user_builtins_with_violet(&update_test_cli(true), || Ok(())));
    result.unwrap();
    let receipt: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    for (harness, base, account) in [
        (SupervisorCli::Claude, ".cas/claude-base", ".claude-named@example.com"),
        (SupervisorCli::Codex, ".cas/codex-base", ".codex-named@example.com"),
    ] {
        let parity = crate::builtins::install_parity_for_harness(harness, &home.join(base));
        assert!(parity.missing.is_empty() && parity.stale.is_empty(), "{base}: {parity:?}");
        let row = receipt["finish_accounts"].as_array().unwrap().iter()
            .find(|row| row["path"] == home.join(base).to_str().unwrap()).unwrap();
        assert_eq!(row["full_catalog"], true, "{row}");
        assert!(home.join(account).join("skills/cas-worker/references/recovery.md").is_file());
    }
}

/// cas-f9c9: `cas update --user` wires agy (`~/.gemini/config`) like Codex and
/// Grok, and never touches the operator's own agy instruction files.
#[test]
fn user_update_installs_agy_skills_mcp_and_hooks_cas_f9c9() {
    use cas_mux::SupervisorCli;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home();
    let update = || {
        let (result, output) = capture_phase(true, || sync_user_builtins_with_violet(&update_test_cli(true), || Ok(())));
        result.unwrap();
        serde_json::from_str::<serde_json::Value>(output.trim()).unwrap()
    };
    assert_eq!(update()["agy_present"], false);
    assert!(!home.join(".gemini").exists(), "agy absent: nothing is created");

    let gemini = home.join(".gemini");
    let config = gemini.join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(home.join("operator-agents.md"), "operator rules\n").unwrap();
    std::os::unix::fs::symlink(home.join("operator-agents.md"), gemini.join("AGENTS.md")).unwrap();
    std::fs::write(gemini.join("GEMINI.md"), "operator gemini\n").unwrap();
    let operator_files = [home.join("operator-agents.md"), gemini.join("GEMINI.md")];
    let operator_bytes = operator_files.clone().map(|path| std::fs::read(path).unwrap());
    std::fs::write(config.join("mcp_config.json"), r#"{"mcpServers":{"other":{"command":"other"}}}"#).unwrap();

    let receipt = update();
    assert_eq!(receipt["agy_present"], true);
    assert!(receipt["agy_builtins_updated"].as_u64().unwrap() > 0, "{receipt}");
    assert_eq!(receipt["agy_config_updated"], true);
    let parity = crate::builtins::install_parity_for_harness(SupervisorCli::Agy, &config);
    assert!(parity.checked > 0 && parity.is_current(), "{parity:?}");
    let json = |name: &str| serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(config.join(name)).unwrap()).unwrap();
    let mcp = json("mcp_config.json");
    assert_eq!(mcp["mcpServers"]["cas"], serde_json::json!({"command": "cas", "args": ["serve"], "eager": true}));
    assert_eq!(mcp["mcpServers"]["other"]["command"], "other", "the operator's own MCP server stays");
    assert_eq!(json("hooks.json")["cas"]["SessionStart"][0]["command"], "CAS_HOOK_HARNESS=agy cas hook SessionStart");

    let files = ["hooks.json", "mcp_config.json"].map(|name| std::fs::read(config.join(name)).unwrap());
    let receipt = update();
    assert_eq!((receipt["agy_builtins_updated"].as_u64(), receipt["agy_config_updated"].as_bool()), (Some(0), Some(false)), "{receipt}");
    assert_eq!(["hooks.json", "mcp_config.json"].map(|name| std::fs::read(config.join(name)).unwrap()), files);
    // pin: Cassy instruction content never replaces the operator's own files.
    assert_eq!(std::fs::read_link(gemini.join("AGENTS.md")).unwrap(), home.join("operator-agents.md"));
    assert_eq!(operator_files.map(|path| std::fs::read(path).unwrap()), operator_bytes);

    // A hooks file Cassy must not rewrite is a warning, not a failed update.
    std::fs::write(config.join("hooks.json"), "[]").unwrap();
    let warnings = update()["builtin_warnings"].as_array().unwrap().clone();
    assert!(warnings.len() == 1 && warnings[0].as_str().unwrap().contains("hooks.json"), "{warnings:?}");
    assert_eq!(std::fs::read_to_string(config.join("hooks.json")).unwrap(), "[]");
}

/// cas-f9c9: project sync writes `.agents/skills` and its ignore entries only
/// for an installed agy; a bare `.agents` directory is not agy.
#[test]
fn project_update_installs_agy_skills_and_ignore_entries_cas_f9c9() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove("CAS_AGENT_ROLE");
    env.set("CAS_SKIP_FACTORY_TOOLING", "1");
    let project = env.home().join("project");
    crate::store::init_cas_dir(&project).unwrap();
    let root = project.join(".cas");
    env.set("CAS_ROOT", &root);
    std::fs::create_dir_all(project.join(".agents")).unwrap();
    std::fs::write(project.join("Cargo.toml"), "[workspace]\n").unwrap();
    let skill = project.join(".agents/skills/cas-worker/SKILL.md");
    let update = || {
        let (result, output) = capture_phase(true, || sync_claude_files_into(&update_test_cli(true), Some(&root), Some(&project)));
        result.unwrap();
        let receipt = output.lines().rev().find(|line| line.starts_with('{')).unwrap_or_default().to_string();
        serde_json::from_str::<serde_json::Value>(&receipt).unwrap_or_else(|error| panic!("{error}: {output}"))
    };
    assert_eq!(update()["agy_builtins_updated"], 0);
    assert!(!skill.exists());

    std::fs::create_dir_all(env.home().join(".gemini")).unwrap();
    assert!(update()["agy_builtins_updated"].as_u64().unwrap() > 0);
    assert!(skill.is_file());
    assert!(project.join(".agents/skills/fallow/SKILL.md").is_file());
    let ignore = std::fs::read_to_string(project.join(".gitignore")).unwrap();
    assert!(ignore.contains("/.agents/skills/cas-worker/SKILL.md"), "{ignore}");
    // agy reads the project's AGENTS.md natively, so that block is its instruction file.
    assert!(std::fs::read_to_string(project.join("AGENTS.md")).unwrap().contains("CAS:BEGIN"));
    assert_eq!(update()["agy_builtins_updated"], 0, "a second run changes nothing");
}

#[test]
fn cas_678d_round1_dry_run_without_user_store_does_not_write() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    std::fs::create_dir_all(env.home().join(".claude")).unwrap();
    let mut args = update_test_args();
    args.dry_run = true;
    let phase = refresh_user_level_store(&args, &update_test_cli(true));
    assert!(matches!(phase, ProjectPhase::Planned(_)));
    args.user = true;
    execute(&args, &update_test_cli(true), None).unwrap();
    assert!(!env.home().join(".claude/skills").exists());
    assert!(!env.home().join(".config/cas/credentials.env").exists());


    // The native project sweep must preview upkeep adoption without changing
    // the config. Discovery excludes /tmp, so use the sanctioned fixture root.
    let fixture = tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
    let project = fixture.path().join("project");
    std::fs::create_dir(&project).unwrap();
    assert!(crate::bounded_process::Command::new("git")
        .args(["init", "--quiet"])
        .arg(&project)
        .status().unwrap().success());
    let root = crate::store::init_cas_dir(&project).unwrap();
    let config_path = root.join("config.toml");
    let original = std::fs::read(&config_path).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_PROJECT_ROOTS", fixture.path());
    env.set_current_dir(&project);
    args.user = false;
    args.all_projects = true;
    args.refresh_receipt = Some(fixture.path().join("refresh.json"));
    let report = refresh_all_projects(
        &args, &update_test_cli(false), Some(&root), None, None, None,
    ).unwrap();
    assert_eq!(report.project_count, 1);
    assert_eq!(std::fs::read(&config_path).unwrap(), original);
    let receipt = read_refresh_receipt(args.refresh_receipt.as_ref().unwrap()).unwrap();
    let changes = receipt["projects"][0]["phase_documents"]["docs_upkeep"][0]["changes"]
        .as_array().expect("dry run must report planned upkeep changes");
    assert_eq!(changes.len(), 3);
    for stage in ["upkeep.codemap = observe", "upkeep.product_overview = observe", "qa.registry.enforce = observe"] {
        assert!(changes.iter().any(|change| change.as_str().unwrap().starts_with(stage)), "{changes:?}");
        assert!(report.verbose_summary.contains(stage), "{}", report.verbose_summary);
    }
}

#[test]
fn personal_codex_finish_prevents_duplicate_builtin_cas_14aa() {
    use cas_mux::SupervisorCli;
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home();
    let accounts = [".codex", ".codex-named@example.com", ".cas/codex-base"];
    for account in accounts {
        std::fs::create_dir_all(home.join(account)).unwrap();
    }
    let cli = update_test_cli(true);
    sync_user_builtins_with_violet(&cli, || Ok(())).unwrap();
    let project = home.join("project");
    crate::builtins::sync_all_builtins_for_project(SupervisorCli::Codex, &project).unwrap();
    let copies: Vec<_> = accounts.iter().map(|account| home.join(account).join("skills/finish/SKILL.md")).collect();
    assert!(copies.iter().all(|path| path.is_file()), "seed the existing builtin upgrade case");

    let personal = home.join(".agents/skills/finish/SKILL.md");
    let customized = "---\nname: finish\ndescription: My wrap-up\n---\nKeep my personal procedure.\n";
    std::fs::create_dir_all(personal.parent().unwrap()).unwrap();
    std::fs::write(&personal, customized).unwrap();
    let (result, human) = capture_phase(true, || sync_user_builtins_with_violet(&update_test_cli(false), || Ok(())));
    result.unwrap();

    crate::builtins::sync_all_builtins_for_project(SupervisorCli::Codex, &project).unwrap();
    for builtin in &copies {
        assert_eq!([&personal, builtin].iter().filter(|path| path.is_file()).count(), 1,
            "Codex must see exactly the personal finish, not {} too", builtin.display());
    }
    assert_eq!(std::fs::read_to_string(&personal).unwrap(), customized);
    // A new account and another update must keep the same precedence.
    let fresh = home.join(".codex-fresh@example.com");
    std::fs::create_dir_all(&fresh).unwrap();
    sync_user_builtins_with_violet(&cli, || Ok(())).unwrap();
    assert!(!fresh.join("skills/finish/SKILL.md").exists());
    assert!(crate::builtins::preview_all_codex_builtins(&fresh).unwrap().iter().all(|file| file.path != "skills/finish/SKILL.md"));
    assert!(!crate::builtins::install_parity_for_harness(SupervisorCli::Codex, &fresh).missing.iter().any(|file| file == "skills/finish/SKILL.md"));

    // A retained managed marker alone is never proof of pristine content.
    let custom_copy = &copies[0];
    let custom_body = "---\nmanaged_by: cas\n---\nMy customized Codex finish.\n";
    std::fs::write(custom_copy, custom_body).unwrap();
    let (result, output) = capture_phase(true, || sync_user_builtins_with_violet(&cli, || Ok(())));
    result.unwrap();
    let receipt: serde_json::Value = serde_json::from_str(output.trim()).unwrap();
    let warnings = receipt["builtin_warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    let warning = warnings[0].as_str().unwrap();
    assert!(warning.contains(personal.to_str().unwrap()) && warning.contains(custom_copy.to_str().unwrap()), "{warning}");
    assert_eq!(std::fs::read_to_string(custom_copy).unwrap(), custom_body);
    let long_profile = format!(".codex-{}@example.com", "operator".repeat(12));
    let long_copy = home.join(&long_profile).join("skills/finish/SKILL.md");
    std::fs::create_dir_all(long_copy.parent().unwrap()).unwrap();
    std::fs::write(&long_copy, custom_body).unwrap();
    let (result, human) = capture_phase(true, || sync_user_builtins_with_violet(&update_test_cli(false), || Ok(())));
    result.unwrap();
    assert!(human.contains("~/.agents/skills/finish/SKILL.md"), "{human}");
    assert!(human.contains("~/.codex/skills/finish/SKILL.md"), "{human}");
    let joined: String = human.split_whitespace().collect();
    assert!(joined.contains(&format!("~/{long_profile}/skills/finish/SKILL.md")), "{human}");
    assert!(human.lines().all(|line| line.chars().count() <= 78), "{human}");
    assert!(!human.contains("...") && !human.contains('—'), "{human}");
    assert_eq!(std::fs::read_to_string(personal).unwrap(), customized);
}

#[test]
fn managed_commit_names_local_only_pr_next_step_cas_3b812() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove("CAS_AGENT_ROLE");
    env.remove("CAS_SKIP_FACTORY_TOOLING");
    let project = cas_6718_drifted_project(env.home());
    let root = project.join(".cas");
    env.set("CAS_ROOT", &root);
    let before = cas_6718_git(&project, &["rev-parse", "HEAD"]);
    let (result, output) = capture_phase(true, || {
        sync_claude_files_into(&update_test_cli(false), Some(&root), Some(&project))
    });
    let report = result.unwrap();
    assert_eq!(report.outcome, "committed");
    assert_ne!(cas_6718_git(&project, &["rev-parse", "HEAD"]), before);
    let next: Vec<_> = output.lines().filter(|line| line.contains("local-only")).collect();
    assert_eq!(next.len(), 1, "committed repair needs one local-only next step: {output}");
    assert!(next[0].contains("origin") && next[0].contains("PR"), "{}", next[0]);
    assert!(next[0].is_ascii() && next[0].len() <= 80, "{}", next[0]);
    let (result, current) = capture_phase(true, || {
        sync_claude_files_into(&update_test_cli(false), Some(&root), Some(&project))
    });
    assert_eq!(result.unwrap().outcome, "current");
    assert!(!current.contains("local-only"), "{current}");
    // The multi-project sweep must not hide a pending PR in successful details.
    let sweep_project = cas_6718_drifted_project(&env.home().join("sweep"));
    let sweep_root = sweep_project.join(".cas");
    env.set("CAS_ROOT", &sweep_root);
    let (phase, _) = capture_phase(true, || refresh_project_files(&update_test_cli(false), &sweep_root, false));
    assert!(matches!(phase, ProjectPhase::Warning(_)), "{phase:?}");
    assert!(phase.detail().contains("local-only") && phase.detail().contains("PR"), "{phase:?}");
}

#[test]
fn managed_sync_commits_on_named_branches_cas_10ad() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove("CAS_AGENT_ROLE");
    env.remove("CAS_SKIP_FACTORY_TOOLING");
    let home = env.home().to_path_buf();
    let mut failures = Vec::new();
    for (branch, outcome) in [
        ("main", "deferred"),
        ("staging", "deferred"),
        ("production", "deferred"),
        ("release/base", "deferred"),
        ("epic/shared", "deferred"),
        ("repair/managed", "committed"),
        ("detached", "staged"),
        ("repair/config-unreadable", "deferred"),
        ("release/shared-state", "deferred"),
        ("repair/unknown-default", "deferred"),
    ] {
        let project = cas_6718_drifted_project(&home.join(branch));
        let root = if branch == "release/shared-state" {
            // A worktree may use the main checkout's store/config without a
            // project-local .cas. Exercise that actual sync call-site pattern.
            // Remove generated rule WIP that needs the local store's authority;
            // this row isolates commit policy after the store moves away.
            cas_6718_git(&project, &["checkout", "--", ".claude/rules/cas/rule-fixture.md"]);
            let shared = home.join("shared-cas-state");
            std::fs::rename(project.join(".cas"), &shared).unwrap();
            shared
        } else {
            project.join(".cas")
        };
        env.set("CAS_ROOT", &root);
        cas_6718_git(&project, &["update-ref", "refs/remotes/origin/production", "HEAD"]);
        cas_6718_git(&project, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/production"]);
        if branch == "detached" {
            cas_6718_git(&project, &["checkout", "--detach", "-q", "HEAD"]);
        } else {
            cas_6718_git(&project, &["checkout", "-qB", branch]);
        }
        if branch == "main" {
            // A same-named tag must not change the checked-out branch identity.
            cas_6718_git(&project, &["tag", "main", "HEAD"]);
        }
        let path = root.join("config.toml");
        let mut config: toml_edit::DocumentMut = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        let configured_base = if branch == "release/shared-state" { branch } else { "release/base" };
        config["factory"]["epic_base_branch"] =
            toml_edit::value(format!("refs/remotes/origin/{configured_base}"));
        std::fs::write(&path, config.to_string()).unwrap();
        if branch == "release/shared-state" {
            let config: crate::config::Config = toml::from_str(&config.to_string()).unwrap();
            std::fs::remove_file(&path).unwrap();
            std::fs::write(root.join("config.yaml"), serde_yaml::to_string(&config).unwrap()).unwrap();
        }
        if branch == "repair/config-unreadable" {
            // A directory fails config reading on every host, including root.
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
        }
        if branch == "repair/unknown-default" {
            cas_6718_git(&project, &["config", "init.defaultBranch", ""]);
            cas_6718_git(&project, &["branch", "-D", "main"]);
            cas_6718_git(&project, &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"]);
            cas_6718_git(&project, &["update-ref", "-d", "refs/remotes/origin/production"]);
        }
        if branch == "main" {
            std::fs::write(project.join("README.md"), "Staged project work\n").unwrap();
            cas_6718_git(&project, &["add", "README.md"]);
        }
        let index = std::fs::read(project.join(".git/index")).unwrap();
        let refs = cas_6718_git(&project, &["show-ref"]);
        let paths = cas_6718_git(&project, &["ls-files"]);
        let files = paths.lines().map(|path| project.join(path)).chain([
            project.join(".claude/skills/cas-search/SKILL.md"),
            root.join("config.toml"),
            root.join("config.yaml"),
            root.join("config.yaml.bak"),
        ])
            .map(|path| (std::fs::read(&path).ok(), path))
            .collect::<Vec<_>>();
        let before = cas_6718_git(&project, &["rev-parse", "HEAD"]);
        let (result, _) = capture_phase(true, || sync_claude_files_into(
            &update_test_cli(branch != "repair/config-unreadable"), Some(&root), Some(&project),
        ));
        let report = match result {
            Ok(report) => report,
            Err(error) => {
                failures.push(format!("{branch}: update aborted: {error}"));
                continue;
            }
        };
        if report.outcome != outcome {
            failures.push(format!("{branch}: expected {outcome}, got {}", report.outcome));
            continue;
        }
        let after = cas_6718_git(&project, &["rev-parse", "HEAD"]);
        let can_commit = outcome == "committed";
        if (after != before) != can_commit || report.commit.is_some() != can_commit {
            failures.push(format!("{branch}: expected can_commit={can_commit}, outcome={}, commit={:?}", report.outcome, report.commit));
        }
        if can_commit {
            assert!(cas_6718_git(&project, &["diff", "--cached", "--name-only"]).is_empty(), "{branch}");
            assert_eq!(cas_6718_git(&project, &["rev-list", "--count", &format!("{}..HEAD", before.trim())]).trim(), "1");
        }
        assert!(report.commit_error.is_none(), "{branch}: {:?}", report.commit_error);
        if outcome == "staged" {
            assert!(report.staged > 0);
            assert!(!cas_6718_git(&project, &["diff", "--cached", "--name-only"]).is_empty());
        }
        if outcome == "deferred" {
            let json = serde_json::to_value(&report).unwrap();
            assert_eq!(json["commit"], serde_json::Value::Null, "{branch}");
            assert_eq!(json["untracked"], 0, "{branch}");
            assert_eq!(json["staged"], 0, "{branch}");
            assert!(json["commit_warning"].is_string(), "{branch}");
            assert_eq!(std::fs::read(project.join(".git/index")).unwrap(), index, "{branch}");
            assert_eq!(cas_6718_git(&project, &["show-ref"]), refs, "{branch}");
            for (original, path) in files {
                assert_eq!(std::fs::read(&path).ok(), original, "{branch}: {}", path.display());
            }
        }
        if branch == "repair/config-unreadable" {
            assert!(path.is_dir(), "update must not replace the unreadable config");
        }
        if branch != "repair/unknown-default" {
            assert_eq!(cas_6718_git(&project, &["rev-parse", "refs/remotes/origin/production"]), before);
        }
        assert!(check_managed_commit(report).is_ok(), "staged guard refusals must exit successfully");
        if branch == "detached" {
            cas_6718_git(&project, &["checkout", "-qB", "repair/detached"]);
            let report = sync_claude_files_into(&update_test_cli(true), Some(&root), Some(&project)).unwrap();
            assert_eq!(report.outcome, "committed", "rerun must clear pure sync staging");
            assert!(cas_6718_git(&project, &["diff", "--cached", "--name-only"]).is_empty());
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn cas_6718_update_repairs_managed_git_drift_and_is_idempotent() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove("CAS_AGENT_ROLE");
    env.remove("CAS_SKIP_FACTORY_TOOLING");
    let project = cas_6718_drifted_project(env.home());
    let unrelated = env.home().join("unrelated");
    std::fs::create_dir(&unrelated).unwrap();
    cas_6718_git(&unrelated, &["init", "-q"]);
    env.set_current_dir(&unrelated);
    let root = project.join(".cas");
    env.set("CAS_ROOT", &root);
    let harnesses = crate::cli::project_files::harnesses(&project);
    assert!(crate::cli::project_files::drift(&project, &harnesses).unwrap() > 0);
    let mut args = update_test_args();
    args.sync = true;
    let original = cas_6718_git(&project, &["status", "--porcelain"]);
    args.dry_run = true;
    execute(&args, &update_test_cli(true), Some(&root)).unwrap();
    assert_eq!(cas_6718_git(&project, &["status", "--porcelain"]), original);
    args.dry_run = false;
    execute(&args, &update_test_cli(true), Some(&root)).unwrap();
    assert!(!unrelated.join(".claude").exists());
    let status = cas_6718_git(&project, &["status", "--porcelain"]);
    assert!(
        status.is_empty(),
        "update left managed drift: {status}\n{}",
        cas_6718_git(&project, &["diff"])
    );
    assert_eq!(cas_6718_git(&project, &["log", "-1", "--format=%s"]).trim(), format!("chore(cas): sync managed files to v{}", env!("CARGO_PKG_VERSION")));
    for path in [
        ".claude/skills/cas/SKILL.md",
        ".claude/skills/cas-writing-tests/SKILL.md",
        ".claude/rules/cas/rule-fixture.md",
        "AGENTS.md",
    ] {
        assert!(project.join(path).is_file());
        assert!(cas_6718_git(&project, &["ls-files", "--", path]).is_empty());
        cas_6718_git(&project, &["check-ignore", path]);
    }
    for path in [
        ".claude/agents/code-reviewer.md",
        ".claude/workflows/cas-code-review.js",
    ] {
        assert!(!project.join(path).exists());
        assert!(cas_6718_git(&project, &["ls-files", "--", path]).is_empty());
    }
    // pin: user bytes outside the CAS block must survive exactly, including blank lines.
    assert!(
        std::fs::read_to_string(project.join("CLAUDE.md"))
            .unwrap()
            .starts_with("Project instructions stay.\n\n")
    );
    assert_eq!(
        crate::cli::project_files::drift(&project, &harnesses).unwrap(),
        0
    );
    // pin: project TOML comments outside the managed MCP table must survive.
    assert!(
        std::fs::read_to_string(project.join(".codex/config.toml"))
            .unwrap()
            .starts_with("# Project Codex preferences\n")
    );
    let hooks: serde_json::Value =
        serde_json::from_slice(&std::fs::read(project.join(".codex/hooks.json")).unwrap()).unwrap();
    assert!(
        hooks["hooks"]["PreToolUse"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["hooks"][0]["command"] == "echo project-codex-hook")
    );
    let first = cas_6718_git(&project, &["rev-parse", "HEAD"]);
    // A repeated refresh covers the same writers without rewriting identical
    // content (cas-df15). Seed an old timestamp instead of sleeping.
    let unchanged = [".claude/settings.json", ".claude/rules/cas/rule-fixture.md"];
    let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000);
    for path in unchanged {
        std::fs::OpenOptions::new().write(true).open(project.join(path)).unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(stamp)).unwrap();
    }
    execute(&args, &update_test_cli(true), Some(&root)).unwrap();
    assert_eq!(cas_6718_git(&project, &["rev-parse", "HEAD"]), first);
    assert!(cas_6718_git(&project, &["status", "--porcelain"]).is_empty());
    for path in unchanged {
        assert_eq!(std::fs::metadata(project.join(path)).unwrap().modified().unwrap(), stamp,
            "unchanged refresh rewrote {path}");
    }

    // Permission membership is unchanged when project tooling reorders the allow list.
    let settings = project.join(".claude/settings.json");
    let original_settings = std::fs::read(&settings).unwrap();
    let mut value: serde_json::Value =
        serde_json::from_slice(&original_settings).unwrap();
    value["permissions"]["allow"]
        .as_array_mut()
        .unwrap()
        .rotate_left(1);
    std::fs::write(settings, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    assert_eq!(
        crate::cli::project_files::drift(&project, &harnesses).unwrap(),
        0,
        "doctor must compare permission membership, not array order"
    );

    // The no-write fast path must still repair changed authoritative inputs.
    std::fs::write(project.join(".claude/settings.json"), original_settings).unwrap();
    let config_path = root.join("config.toml");
    let mut config: toml_edit::DocumentMut = std::fs::read_to_string(&config_path).unwrap().parse().unwrap();
    config["hooks"]["pre_tool_use"]["timeout"] = toml_edit::value(300_000);
    std::fs::write(config_path, config.to_string()).unwrap();
    let store = crate::store::open_rule_store(&root).unwrap();
    let mut rule = store.get("rule-fixture").unwrap();
    rule.content = "Changed authoritative input must still be repaired".into();
    store.update(&rule).unwrap();
    execute(&args, &update_test_cli(true), Some(&root)).unwrap();
    assert!(std::fs::read_to_string(project.join(unchanged[1])).unwrap().contains(&rule.content));
    let settings: serde_json::Value = serde_json::from_slice(
        &std::fs::read(project.join(unchanged[0])).unwrap()).unwrap();
    assert!(settings["hooks"]["PreToolUse"].as_array().unwrap().iter()
        .any(|group| group["hooks"][0]["timeout"] == 300));

    let linked = env.home().join("linked");
    cas_6718_git(&project, &[
        "worktree", "add", "-qb", "repair/linked", linked.to_str().unwrap(), "main",
    ]);
    let primary_head = cas_6718_git(&project, &["rev-parse", "HEAD"]);
    let primary_index = std::fs::read(project.join(".git/index")).unwrap();
    let linked_head = cas_6718_git(&linked, &["rev-parse", "HEAD"]);
    let nested = linked.join(".claude");
    env.set_current_dir(&nested);
    let (result, output) = capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
    result.unwrap();
    let receipt: serde_json::Value = output.lines().last().unwrap().parse().unwrap();
    assert_eq!(receipt["managed_files"]["outcome"], "committed");
    assert_ne!(cas_6718_git(&linked, &["rev-parse", "HEAD"]), linked_head);
    assert_eq!(cas_6718_git(&project, &["rev-parse", "HEAD"]), primary_head);
    assert_eq!(std::fs::read(project.join(".git/index")).unwrap(), primary_index);
    for path in [".cas/cas.db", ".cas/config.toml", ".cas/config.yaml"] {
        assert!(!linked.join(path).exists(), "unexpected local store file: {path}");
    }
    assert!(std::fs::read_to_string(linked.join(unchanged[1])).unwrap().contains(&rule.content));
    let hook_timeouts = |settings: &str| {
        let settings: serde_json::Value = serde_json::from_str(settings).unwrap();
        settings["hooks"]["PreToolUse"].as_array().unwrap().iter()
            .filter_map(|group| group["hooks"][0]["timeout"].as_u64())
            .collect::<Vec<_>>()
    };
    let working = hook_timeouts(&std::fs::read_to_string(linked.join(unchanged[0])).unwrap());
    let committed = hook_timeouts(&cas_6718_git(&linked, &["show", "HEAD:.claude/settings.json"]));
    assert!(working.contains(&300) && committed.contains(&300), "working: {working:?}, committed: {committed:?}");

    let fresh = env.home().join("fresh-consumer");
    std::fs::create_dir_all(fresh.join(".claude")).unwrap();
    let instructions = "# Project guidance\n\nUse the project's own fixtures.\n";
    std::fs::write(fresh.join("CLAUDE.md"), instructions).unwrap();
    cas_6718_git(&fresh, &["init", "-q", "-b", "main"]);
    cas_6718_git(&fresh, &["add", "CLAUDE.md"]);
    cas_6718_git(
        &fresh,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "project baseline",
        ],
    );
    let baseline = cas_6718_git(&fresh, &["rev-parse", "HEAD"]);
    let fresh_root = fresh.join(".cas");
    env.set_current_dir(&fresh);
    env.set("CAS_ROOT", &fresh_root);
    env.set("CAS_INIT_NO_TIMEOUT", "1");
    crate::cli::init::execute(
        &crate::cli::init::InitArgs {
            yes: true,
            no_integrations: true,
            ..Default::default()
        },
        &update_test_cli(false),
    )
    .unwrap();
    cas_6718_git(&fresh, &["checkout", "-qb", "repair/managed-files"]);
    let sync = || {
        let (result, output) =
            capture_phase(true, || execute(&args, &update_test_cli(true), Some(&fresh_root)));
        result.unwrap();
        serde_json::from_str::<serde_json::Value>(output.lines().last().unwrap()).unwrap()
    };
    let applied = sync();
    assert_eq!(applied["managed_files"]["outcome"], "committed");
    assert_eq!(cas_6718_git(&fresh, &["rev-parse", "HEAD^", "main"]), baseline.repeat(2));
    let head = cas_6718_git(&fresh, &["rev-parse", "HEAD"]);
    assert_eq!(applied["managed_files"]["commit"], head.trim());
    assert!(cas_6718_git(&fresh, &["show", "HEAD:CLAUDE.md"]).contains(instructions));
    for path in [".cas/probe", ".env.worktree", ".fallow/probe"] {
        cas_6718_git(&fresh, &["check-ignore", "--", path]);
    }
    let status = || cas_6718_git(&fresh, &["status", "--porcelain", "--", "CLAUDE.md", ".gitignore"]);
    let first = status();
    assert!(first.is_empty(), "fresh init left tracked managed residue: {first}");
    let index = std::fs::read(fresh.join(".git/index")).unwrap();
    let repeated = sync();
    assert_eq!(repeated["managed_files"]["outcome"], "current");
    assert_eq!(cas_6718_git(&fresh, &["rev-parse", "HEAD"]), head);
    assert_eq!(std::fs::read(fresh.join(".git/index")).unwrap(), index);
    assert!(status().is_empty());
}

#[test]
fn cas_6718_update_preserves_project_edits_hooks_and_existing_staging() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    // Model the supervisor actor in this isolated handler fixture.
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.remove("CAS_SKIP_FACTORY_TOOLING");
    let project = cas_6718_drifted_project(env.home());
    let root = project.join(".cas");
    env.set("CAS_ROOT", &root);
    let head = cas_6718_git(&project, &["rev-parse", "HEAD"]);
    std::fs::write(project.join("README.md"), "Staged project work\n").unwrap();
    cas_6718_git(&project, &["add", "README.md"]);
    let staged_readme = cas_6718_git(&project, &["show", ":README.md"]);
    let outside = "Unstaged project instruction.\n\n";
    let claude = project.join("CLAUDE.md");
    std::fs::write(
        &claude,
        format!("{outside}{}", std::fs::read_to_string(&claude).unwrap()),
    )
    .unwrap();
    let command = "echo project-owned-hook";
    let settings = serde_json::json!({"theme":"project", "hooks":{"PreToolUse":[{"hooks":[{"type":"command", "command":command}]}]}});
    std::fs::write(project.join(".claude/settings.json"), settings.to_string()).unwrap();
    let mut args = update_test_args();
    args.sync = true;
    let (result, output) =
        capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
    result.unwrap();
    let receipt: serde_json::Value = output.lines().last().unwrap().parse().unwrap();
    assert_eq!(receipt["managed_files"]["outcome"], "staged");
    assert_eq!(cas_6718_git(&project, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        cas_6718_git(&project, &["show", ":README.md"]),
        staged_readme
    );
    assert!(
        cas_6718_git(&project, &["diff", "--cached", "--name-only"])
            .lines()
            .any(|p| p == "README.md")
    );
    assert!(
        std::fs::read_to_string(&claude)
            .unwrap()
            .starts_with(outside)
    );
    assert!(!cas_6718_git(&project, &["show", ":CLAUDE.md"]).contains(outside));
    let actual: serde_json::Value =
        serde_json::from_slice(&std::fs::read(project.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert!(
        actual["hooks"]["PreToolUse"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["hooks"][0]["command"] == command)
    );
    assert!(!cas_6718_git(&project, &["show", ":.claude/settings.json"]).contains(command));
    assert!(
        project
            .join(".claude/skills/cas-personal/SKILL.md")
            .is_file()
    );
    // cas-c754: the preceding sync wrote and staged settings, but HEAD is
    // still the project's old version. A new hook projection must recognize
    // those prior Cassy bytes rather than blaming them on the operator.
    let config_path = root.join("config.toml");
    let mut config: toml_edit::DocumentMut = std::fs::read_to_string(&config_path).unwrap().parse().unwrap();
    config["hooks"]["pre_tool_use"]["timeout"] = toml_edit::value(300_000);
    std::fs::write(config_path, config.to_string()).unwrap();
    let (result, output) = capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
    result.unwrap();
    let receipt: serde_json::Value = output.lines().last().unwrap().parse().unwrap();
    assert_eq!(receipt["managed_files"]["conflicts"], serde_json::json!([]),
        "settings written by the previous sync are not a user conflict: {receipt}");
    let settings: serde_json::Value = serde_json::from_slice(&std::fs::read(project.join(".claude/settings.json")).unwrap()).unwrap();
    assert!(settings["hooks"]["PreToolUse"].as_array().unwrap().iter()
        .any(|group| group["hooks"][0]["timeout"] == 300));
    // Ignore exceptions and staged edits to owned text are both preflight conflicts.
    for (path, suffix) in [
        (".gitignore", "\n!/AGENTS.md\n"),
        ("CLAUDE.md", "manual managed edit"),
        (".claude/settings.json", "echo user-owned-statusline"),
        (".mcp.json", "user-owned-mcp"),
        (".codex/config.toml", "user-owned-mcp"),
        (".codex/hooks.json", "user-owned-timeout"),
    ] {
        let file = project.join(path);
        let original = std::fs::read_to_string(&file).unwrap();
        let conflicted = if path == "CLAUDE.md" {
            original.replace("@AGENTS.md", suffix)
        } else if path == ".claude/settings.json" {
            original.replace("cas statusline --with-session", suffix)
        } else if path == ".mcp.json" {
            let mut value: serde_json::Value = serde_json::from_str(&original).unwrap();
            value["mcpServers"]["cas"]["command"] = suffix.into();
            value.to_string()
        } else if path == ".codex/config.toml" {
            let mut value: toml_edit::DocumentMut = original.parse().unwrap();
            value["mcp_servers"]["cs"]["command"] = toml_edit::value(suffix);
            value.to_string()
        } else if path == ".codex/hooks.json" {
            let mut value: serde_json::Value = serde_json::from_str(&original).unwrap();
            let hook = value["hooks"]["PreToolUse"].as_array_mut().unwrap().iter_mut()
                .flat_map(|group| group["hooks"].as_array_mut().unwrap().iter_mut())
                .find(|hook| hook["command"].as_str().is_some_and(|command| command.contains("cas hook"))).unwrap();
            hook["timeout"] = 999.into();
            value.to_string()
        } else {
            format!("{original}{suffix}")
        };
        std::fs::write(&file, &conflicted).unwrap();
        if path == "CLAUDE.md" {
            cas_6718_git(&project, &["add", path]);
        }
        let index = cas_6718_git(&project, &["ls-files", "--stage"]);
        let builtin = project.join(".claude/skills/cas-writing-tests/SKILL.md");
        std::fs::remove_file(&builtin).unwrap();
        let (result, output) =
            capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
        result.unwrap();
        let receipt: serde_json::Value = output.lines().last().unwrap().parse().unwrap();
        assert!(
            receipt["managed_files"]["conflicts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p == path),
            "{receipt}"
        );
        assert!(builtin.is_file(), "a conflict on {path} must not skip the other builtin writers");
        if path == ".gitignore" {
            let (result, human) = capture_phase(true, || {
                execute(&args, &update_test_cli(false), Some(&root))
            });
            result.unwrap();
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), conflicted);
        assert_eq!(cas_6718_git(&project, &["ls-files", "--stage"]), index);
        std::fs::write(file, original).unwrap();
    }

    // A refused automatic commit differs from the intentional staging above.
    // Keep Git/hooks real and preserve their refusal instead of disabling them.
    // Native discovery deliberately rejects /tmp and artifact roots.
    let host = tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
    env.set("CODEX_HOME", env.home().join(".codex"));
    env.set("CAS_TEST_CODEX_CONFIG_ROOT", host.path());
    env.set("HOME", host.path());
    env.set("XDG_CONFIG_HOME", host.path().join(".config"));
    env.set("CAS_CREDENTIALS_FILE", host.path().join("credentials.env"));
    let mut diagnostic_failures = Vec::new();
    #[cfg(unix)]
    for mode in ["deferred-projects", "all-projects", "sync", "worker-sync", "commit-msg-sync", "human-sync"] {
        use std::os::unix::fs::PermissionsExt;
        let fixture_home = host.path().join(mode);
        let project = cas_6718_drifted_project(&fixture_home);
        let root = project.join(".cas");
        env.set("CAS_ROOT", &root);
        env.set("CAS_CLONE_PATH", &project);
        env.set("CAS_AGENT_ROLE", if mode == "worker-sync" { "worker" } else { "supervisor" });
        env.set("CAS_PROJECT_ROOTS", &fixture_home);
        env.set_current_dir(&project);
        let deferred = mode == "deferred-projects";
        if deferred {
            cas_6718_git(&project, &["checkout", "-q", "main"]);
        } else {
            cas_6718_git(&project, &["branch", "-M", "repair/hook-refusal"]);
        }
        let head = cas_6718_git(&project, &["rev-parse", "HEAD"]);
        let readme = project.join("README.md");
        std::fs::write(&readme, "Unstaged user work survives refusal\n").unwrap();
        let user_before = std::fs::read(&readme).unwrap();
        let hook = project.join(".git/hooks/pre-commit");
        let commit_msg = mode == "commit-msg-sync";
        std::fs::write(
            &hook,
            if commit_msg {
                "#!/bin/sh\nexit 0\n"
            } else {
                "#!/bin/sh\necho 'pre-commit: fixture refuses the managed commit' >&2\nexit 1\n"
            },
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let message_hook = project.join(".git/hooks/commit-msg");
        if commit_msg {
            std::fs::write(&message_hook,
                "#!/bin/sh\necho 'commit-msg: fixture refuses the managed commit' >&2\nexit 1\n").unwrap();
            std::fs::set_permissions(&message_hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let message_hook_before = std::fs::read(&message_hook).ok();
        let hook_before = std::fs::read(&hook).unwrap();
        let config_before = std::fs::read(project.join(".git/config")).unwrap();
        let mut args = update_test_args();
        args.all_projects = deferred || mode == "all-projects";
        args.sync = !args.all_projects;
        let human = mode == "human-sync";
        env.set("COLUMNS", "80");
        let (result, output) =
            capture_phase(true, || execute(&args, &update_test_cli(!human), Some(&root)));
        if deferred {
            result.unwrap();
            let receipt: serde_json::Value = output.lines().last().unwrap().parse().unwrap();
            assert_eq!(receipt["refresh_status"], "partial");
            let managed = &receipt["projects"][0]["phase_documents"]["skills"][0]["managed_files"];
            assert_eq!(managed["outcome"], "deferred");
            assert_eq!(managed["commit"], serde_json::Value::Null);
            assert!(managed["commit_warning"].is_string());
            assert_eq!(cas_6718_git(&project, &["rev-parse", "HEAD"]), head);
            assert_eq!(std::fs::read(&readme).unwrap(), user_before);
            continue;
        }
        assert!(
            result.is_err(),
            "{mode}: refused commit must make update incomplete, got success:\n{output}"
        );
        if human {
            let error = format!("[ERROR] {}", result.unwrap_err());
            let visible = format!("{output}{error}");
            if visible.matches("pre-commit: fixture refuses").count() != 1
                || visible.matches("--show-origin").count() != 1
                || error.lines().any(|line| ratatui::text::Line::from(line).width() > 80)
            {
                diagnostic_failures.push(format!(
                    "human sync repeats or overflows: causes={}, remedies={}; {error}",
                    visible.matches("pre-commit: fixture refuses").count(),
                    visible.matches("--show-origin").count(),
                ));
            }
        } else {
            let rows = output
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .collect::<Vec<_>>();
            assert_eq!(rows.len(), 1, "{mode}: expected one JSON receipt:\n{output}");
            let receipt = &rows[0];
            // cas-fd1e: the all-projects receipt owns each phase's documents;
            // sync still reports managed files directly. Both preserve the refusal.
            let managed = if mode == "all-projects" {
                receipt.pointer("/projects/0/phase_documents/skills/0/managed_files")
            } else {
                receipt.get("managed_files")
            }
            .unwrap_or_else(|| panic!("{mode}: missing managed-file receipt:\n{output}"));
            assert_eq!(managed["outcome"], "commit_failed", "{output}");
            assert!(
                managed["conflicts"].as_array().unwrap().is_empty(),
                "{output}"
            );
            let reason = managed["commit_error"]
                .as_str()
                .expect("distinct commit error");
            assert!(
                reason.contains(if commit_msg { "commit-msg: fixture refuses" } else { "pre-commit: fixture refuses" })
                    && reason.contains("--show-origin"),
                "{reason}"
            );
            if commit_msg {
                if reason.contains("active pre-commit hook") || !reason.contains("hooks directory") {
                    diagnostic_failures.push(format!("commit-msg refusal misattributed: {reason}"));
                }
            }
            if mode == "all-projects" {
                assert_eq!(receipt["refresh_status"], "refresh_failed", "{output}");
                assert!(
                    receipt["projects"][0]["skills"]
                        .as_str()
                        .unwrap()
                        .starts_with("FAILED:"),
                    "{output}"
                );
            }
        }
        assert_eq!(cas_6718_git(&project, &["rev-parse", "HEAD"]), head);
        assert!(!cas_6718_git(&project, &["diff", "--cached", "--name-only"]).is_empty());
        assert_eq!(std::fs::read(&readme).unwrap(), user_before);
        assert_eq!(std::fs::read(&hook).unwrap(), hook_before);
        assert_eq!(std::fs::read(&message_hook).ok(), message_hook_before);
        assert_eq!(
            std::fs::read(project.join(".git/config")).unwrap(),
            config_before
        );
    }
    assert!(diagnostic_failures.is_empty(), "{diagnostic_failures:#?}");
}

#[test]
fn cas_9815_update_distinguishes_old_shipped_skill_from_user_delta() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove("CAS_AGENT_ROLE");
    env.remove("CAS_SKIP_FACTORY_TOOLING");
    // Exact flat-source blob dce50663ef7eb3cb5d8c0dd2dc237f741d8c99e8,
    // also observed read-only in Penguinz after a previous Cassy sync.
    let old = include_str!("../../../tests/fixtures/managed-files/cas-worker-pre-3.61.md");
    let path = ".claude/skills/cas-worker/SKILL.md";
    let current = crate::builtins::BUILTIN_SKILLS
        .iter()
        .find(|f| f.path == "skills/cas-worker/SKILL.md")
        .unwrap()
        .content;
    for user_delta in [false, true] {
        let fixture_home = env.home().join(if user_delta { "edited" } else { "old" });
        let project = cas_6718_drifted_project(&fixture_home);
        let root = project.join(".cas");
        env.set("CAS_ROOT", &root);
        let file = project.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, current).unwrap();
        cas_6718_git(&project, &["add", "-f", path]);
        cas_6718_git(&project, &["commit", "-qm", "tracked managed baseline"]);
        let working = format!(
            "{old}{}",
            if user_delta {
                "\nProject-specific instruction.\n"
            } else {
                ""
            }
        );
        std::fs::write(&file, &working).unwrap();
        let index = cas_6718_git(&project, &["show", &format!(":{path}")]);
        let mut args = update_test_args();
        args.sync = true;
        let (result, output) =
            capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
        result.unwrap();
        let receipt: serde_json::Value =
            serde_json::from_str(output.lines().last().unwrap()).unwrap();
        let conflicts = receipt["managed_files"]["conflicts"].as_array().unwrap();
        if user_delta {
            assert!(conflicts.iter().any(|p| p == path), "{receipt}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), working);
            assert_eq!(cas_6718_git(&project, &["show", &format!(":{path}")]), index);
        } else {
            assert!(
                conflicts.is_empty(),
                "old Cassy output blocked update: {receipt}"
            );
            assert_eq!(std::fs::read_to_string(&file).unwrap(), current);
            assert!(cas_6718_git(&project, &["status", "--porcelain"]).is_empty());
            assert!(cas_6718_git(&project, &["ls-files", "--", path]).is_empty());
        }
    }
}

/// cas-3199: gabber's frozen state. v3.82.0 retired four catalog paths, but the
/// uncommitted managed `.gitignore` block from Cassy's own v3.81.0 sync still
/// lists them; that earlier write must be repaired, not read as a user edit.
/// A real edit is preserved alone and remains visible in the sweep and SessionStart.
#[test]
fn retired_cassy_ignore_lines_are_repaired_and_real_conflicts_fail_cas_3199() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove("CAS_AGENT_ROLE");
    env.remove("CAS_SKIP_FACTORY_TOOLING");
    let project = cas_6718_drifted_project(env.home());
    let root = project.join(".cas");
    env.set("CAS_ROOT", &root);
    let mut args = update_test_args();
    args.sync = true;
    let (result, _) = capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
    result.unwrap();
    cas_6718_git(&project, &["add", "-A"]);
    cas_6718_git(&project, &["commit", "-qm", "commit Cassy's managed block", "--allow-empty"]);
    // cas-c754: bootstrap pre-receipt installs from the exact known statusline
    // projection while unchanged old hooks stay equal to their committed base.
    let settings_path = project.join(".claude/settings.json");
    let current_settings = std::fs::read_to_string(&settings_path).unwrap();
    std::fs::write(&settings_path, current_settings.replace("cas statusline --with-session", "cas statusline")).unwrap();
    cas_6718_git(&project, &["add", ".claude/settings.json"]);
    cas_6718_git(&project, &["commit", "-qm", "prior statusline release"]);
    std::fs::write(&settings_path, current_settings).unwrap();
    let prior_receipt = root.join("cache/managed-project-writes.json");
    if prior_receipt.exists() { std::fs::remove_file(prior_receipt).unwrap(); }
    let config_path = root.join("config.toml");
    let mut config: toml_edit::DocumentMut = std::fs::read_to_string(&config_path).unwrap().parse().unwrap();
    config["hooks"]["pre_tool_use"]["timeout"] = toml_edit::value(300_000);
    std::fs::write(config_path, config.to_string()).unwrap();
    let (result, output) = capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
    result.unwrap();
    let receipt: serde_json::Value = output.lines().last().unwrap().parse().unwrap();
    assert_eq!(receipt["managed_files"]["conflicts"], serde_json::json!([]), "known statusline migration must not require an existing receipt: {receipt}");
    let retired = [
        "skills/cas-release-report/references/default-tokens.json",
        "skills/cas-release-report/scripts/check-pdf.py",
        "skills/cas-sow-delivery-report/scripts/inline-images.py",
        "skills/cas-sow-delivery-report/scripts/print-pdf.mjs",
    ];
    let lines: Vec<_> = [".claude", ".grok", ".opencode"].iter()
        .flat_map(|dir| retired.iter().map(move |path| format!("/{dir}/{path}")))
        .collect();
    let gitignore = project.join(".gitignore");
    let committed = std::fs::read_to_string(&gitignore).unwrap();
    assert!(!lines.iter().any(|line| committed.lines().any(|l| l == line)), "fixture paths must be retired");
    let end = crate::builtins::BUILTIN_GITIGNORE_END;
    let with_block_lines = |extra: &[String]| committed.replace(end, &format!("{}\n{end}", extra.join("\n")));
    std::fs::write(&gitignore, with_block_lines(&lines)).unwrap();
    let (result, output) = capture_phase(true, || execute(&args, &update_test_cli(true), Some(&root)));
    result.unwrap();
    let receipt: serde_json::Value = serde_json::from_str(output.lines().last().unwrap()).unwrap();
    assert_eq!(receipt["managed_files"]["conflicts"], serde_json::json!([]), "{receipt}");
    assert_eq!(std::fs::read_to_string(&gitignore).unwrap(), committed);

    let user_line = vec!["/user-owned-output".to_string()];
    std::fs::write(&gitignore, with_block_lines(&user_line)).unwrap();
    let (phase, _) = capture_phase(true, || refresh_project_files(&update_test_cli(true), &root, false));
    let ProjectPhase::Warning(reason) = phase else { panic!("a partial sync must name its preserved conflict: {phase:?}") };
    assert!(reason.contains(".gitignore"), "{reason}");
    let banner = crate::hooks::handlers::session_hygiene::build_session_start_managed_conflict_banner_sized(&root)
        .expect("SessionStart must report the blocked sync");
    assert!(banner.full.contains("  ! .gitignore\n"), "{}", banner.full);
    std::fs::write(&gitignore, &committed).unwrap();
    let (phase, _) = capture_phase(true, || refresh_project_files(&update_test_cli(true), &root, false));
    assert!(!phase.failed(), "{phase:?}");
    assert!(crate::hooks::handlers::session_hygiene::build_session_start_managed_conflict_banner_sized(&root).is_none());
}
