use std::cell::RefCell;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use crate::cli::integrate::violet::run;
use crate::cli::integrate::violet_retirement;
use crate::test_env_guard::TestEnvGuard;

use super::super::credentials::{load_machine_credentials_with_installer, profile_source_line};
use super::super::hub::{
    BypassReadError, BypassReader, DeviceIdentity, HubClient, HubClientError, SecretPrompt,
    provision_credentials_with_cloud_token,
};
use super::*;

fn legacy_token(label: &str) -> String {
    format!("{}_{label}", violet_compatibility().legacy_token_prefix)
}

fn legacy_env_prefix() -> &'static str {
    violet_compatibility()
        .legacy_token_prefix
        .strip_suffix("SLACK_TOKEN")
        .unwrap()
}

#[test]
fn cas_678d_round1_static_canonical_profile_is_imported_without_editing_profile() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    env.set("SHELL", "/bin/bash");
    env.set("CAS_CREDENTIALS_FILE", home.join("credentials.env"));
    env.remove("VIOLET_SLACK_TOKEN_PROFILE_FIXTURE");
    let original = "export VIOLET_SLACK_TOKEN_PROFILE_FIXTURE='static-fixture'\n";
    fs::write(home.join(".profile"), original).unwrap();
    let resolved = update_machine_credentials().unwrap();
    assert_eq!(
        resolved
            .get("VIOLET_SLACK_TOKEN_PROFILE_FIXTURE")
            .map(String::as_str),
        Some("static-fixture")
    );
    assert_eq!(fs::read_to_string(home.join(".profile")).unwrap(), original);
    assert_eq!(
        cas_pty::violet_env::resolved_environment(&[], &[])
            .get("VIOLET_SLACK_TOKEN_PROFILE_FIXTURE"),
        resolved.get("VIOLET_SLACK_TOKEN_PROFILE_FIXTURE")
    );
}

#[test]
fn cas_678d_round1_import_skips_shell_expressions_and_live_exports() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    env.set("XDG_CONFIG_HOME", home.join(".config"));
    env.set("CAS_CREDENTIALS_FILE", home.join("credentials.env"));
    env.set("SHELL", "/bin/bash");
    env.set(legacy_token("EXTERNAL"), "keychain-fixture");
    for name in [
        legacy_token("EXPRESSION"),
        "VIOLET_SLACK_TOKEN_EXPRESSION".into(),
        "VIOLET_SLACK_TOKEN_EXTERNAL".into(),
    ] {
        env.remove(name);
    }
    let original = format!(
        "export {}='$(pass show secret)'\nexport {}='static-profile-fixture'\n",
        legacy_token("EXPRESSION"),
        legacy_token("EXTERNAL")
    );
    fs::write(home.join(".profile"), &original).unwrap();
    let values = update_machine_credentials().unwrap();
    assert!(!values.contains_key("VIOLET_SLACK_TOKEN_EXPRESSION"));
    assert!(!values.contains_key("VIOLET_SLACK_TOKEN_EXTERNAL"));
    assert!(!home.join("credentials.env").exists());
    assert_eq!(fs::read_to_string(home.join(".profile")).unwrap(), original);
    violet_retirement::retire_installed_hub(None).unwrap();
    assert!(!home.join("credentials.env").exists());
}

#[test]
fn cas_678d_round1_real_cli_launch_builders_load_the_same_environment_as_update() {
    let mut env = TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    let file = home.join("credentials.env");
    env.set("CAS_CREDENTIALS_FILE", &file);
    env.set("VIOLET_SLACK_TOKEN_LAUNCH_FIXTURE", "");
    fs::write(
        &file,
        "export VIOLET_SLACK_TOKEN_LAUNCH_FIXTURE='launch-fixture'\n",
    )
    .unwrap();
    #[cfg(unix)]
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(home.join(".claude.json"), r#"{"mcpServers":{"violet":{"headers":{"Authorization":"Bearer ${VIOLET_SLACK_TOKEN_LAUNCH_FIXTURE}"}}}}"#).unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(
        home.join(".codex/config.toml"),
        "[mcp_servers.violet]\nbearer_token_env_var='VIOLET_SLACK_TOKEN_LAUNCH_FIXTURE'\n",
    )
    .unwrap();
    let expected = cas_pty::violet_env::resolved_environment(&[], &[]);
    for command in [
        crate::cli::claude::build_claude_command(
            "main",
            &home.join(".claude"),
            &["--no-chrome".into()],
        ),
        crate::cli::codex::build_codex_command("main", &home.join(".codex"), &[]),
    ] {
        let actual = command
            .get_envs()
            .find(|(name, _)| *name == "VIOLET_SLACK_TOKEN_LAUNCH_FIXTURE")
            .and_then(|(_, value)| value)
            .and_then(|v| v.to_str());
        assert_eq!(
            actual,
            expected
                .get("VIOLET_SLACK_TOKEN_LAUNCH_FIXTURE")
                .map(String::as_str)
        );
        assert_eq!(actual, Some("launch-fixture"));
    }
    assert!(!home.join(".profile").exists());
}

#[test]
fn cas_678d_update_keeps_legacy_shell_exports_usable_after_reference_rename() {
    let mut env = TestEnvGuard::temp_home();
    for name in std::env::vars_os()
        .map(|(name, _)| name)
        .collect::<Vec<_>>()
    {
        if name.to_string_lossy().starts_with("VIOLET_")
            || name.to_string_lossy().starts_with(legacy_env_prefix())
        {
            env.remove(&name);
        }
    }
    let home = env.home().to_path_buf();
    let credentials = home.join("credentials.env");
    env.set("XDG_CONFIG_HOME", home.join(".config"));
    env.set("CAS_CREDENTIALS_FILE", &credentials);
    env.set("SHELL", "/bin/bash");
    env.set(legacy_token("LAPTOP"), "");
    env.set(&violet_compatibility().legacy_bypass_env, "");
    let profile_text = format!(
        "export {}='{FAKE_TOKEN}'\nexport {}='{FAKE_BYPASS}'\n",
        legacy_token("LAPTOP"),
        violet_compatibility().legacy_bypass_env
    );
    fs::write(home.join(".profile"), &profile_text).unwrap();
    let values = update_machine_credentials().unwrap();
    assert_eq!(
        values.get("VIOLET_SLACK_TOKEN_LAPTOP").map(String::as_str),
        Some(FAKE_TOKEN)
    );
    assert_eq!(
        values.get(VIOLET_DEFAULT_BYPASS_ENV).map(String::as_str),
        Some(FAKE_BYPASS)
    );
    let raw = fs::read_to_string(&credentials).unwrap();
    assert!(!raw.contains(legacy_env_prefix()));
    assert!(raw.contains("export VIOLET_SLACK_TOKEN_LAPTOP="));
    assert!(raw.contains("export VIOLET_VERCEL_BYPASS="));
    assert_eq!(
        fs::read_to_string(home.join(".profile")).unwrap(),
        profile_text
    );
    env.set("VIOLET_SLACK_TOKEN_LAPTOP", "");
    assert_eq!(
        load_machine_credentials_with_installer(&[], |name, value| env.set(name, value)).unwrap(),
        2
    );
    assert_eq!(
        std::env::var("VIOLET_SLACK_TOKEN_LAPTOP").unwrap(),
        FAKE_TOKEN
    );
    env.set("VIOLET_SLACK_TOKEN_LAPTOP", "");
    assert_eq!(
        load_machine_credentials_with_installer(
            &["VIOLET_SLACK_TOKEN_LAPTOP".into()],
            |name, value| env.set(name, value)
        )
        .unwrap(),
        0
    );
    assert_eq!(std::env::var("VIOLET_SLACK_TOKEN_LAPTOP").unwrap(), "");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(credentials).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[cfg(feature = "mcp-proxy")]
#[test]
fn worker_machine_bootstrap_respects_denials_and_supervisor_retains_credentials_gh_1047() {
    let mut env = TestEnvGuard::temp_home();
    let credentials = env.home().join("credentials.env");
    std::fs::write(
        &credentials,
        "export WORKER_DENIED_FIXTURE_TOKEN='denied-fixture'\n\
         export WORKER_ALLOWED_FIXTURE_TOKEN='allowed-fixture'\n\
         export WORKER_EMPTY_FIXTURE_TOKEN='   '\n\
         export WORKER_EXPORTED_EMPTY_FIXTURE_TOKEN='file-fixture'\n",
    )
    .unwrap();
    #[cfg(unix)]
    fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600)).unwrap();
    env.set("CAS_CREDENTIALS_FILE", &credentials);
    env.remove("WORKER_DENIED_FIXTURE_TOKEN");
    env.remove("WORKER_ALLOWED_FIXTURE_TOKEN");
    env.remove("WORKER_EMPTY_FIXTURE_TOKEN");
    env.set("WORKER_EXPORTED_EMPTY_FIXTURE_TOKEN", "");
    assert_eq!(
        load_machine_credentials_with_installer(
            &["WORKER_DENIED_FIXTURE_TOKEN".into()],
            |name, value| env.set(name, value),
        )
        .unwrap(),
        1,
    );
    assert!(std::env::var_os("WORKER_DENIED_FIXTURE_TOKEN").is_none());
    assert_eq!(
        std::env::var("WORKER_ALLOWED_FIXTURE_TOKEN").unwrap(),
        "allowed-fixture"
    );
    assert!(std::env::var_os("WORKER_EMPTY_FIXTURE_TOKEN").is_none());
    assert_eq!(
        std::env::var("WORKER_EXPORTED_EMPTY_FIXTURE_TOKEN").unwrap(),
        ""
    );
    assert_eq!(
        load_machine_credentials_with_installer(
            &["WORKER_DENIED_FIXTURE_TOKEN".into()],
            |name, value| env.set(name, value),
        )
        .unwrap(),
        0,
        "repeated worker bootstrap must not restore a denied credential",
    );
    env.set("WORKER_ALLOWED_FIXTURE_TOKEN", "existing-fixture");
    assert_eq!(
        load_machine_credentials_with_installer(&[], |name, value| env.set(name, value)).unwrap(),
        1,
    );
    assert_eq!(
        std::env::var("WORKER_DENIED_FIXTURE_TOKEN").unwrap(),
        "denied-fixture"
    );
    assert_eq!(
        std::env::var("WORKER_ALLOWED_FIXTURE_TOKEN").unwrap(),
        "existing-fixture"
    );
    assert!(std::env::var_os("WORKER_EMPTY_FIXTURE_TOKEN").is_none());
    assert_eq!(
        std::env::var("WORKER_EXPORTED_EMPTY_FIXTURE_TOKEN").unwrap(),
        ""
    );
}

struct FakeHub {
    creates: RefCell<Vec<std::result::Result<(String, Option<String>), HubClientError>>>,
    bypasses: RefCell<Vec<std::result::Result<String, HubClientError>>>,
    labels: RefCell<Vec<String>>,
    cloud_tokens: RefCell<Vec<String>>,
}

fn take_hub_response<T>(responses: &RefCell<Vec<T>>, method: &str) -> T {
    let mut responses = responses.borrow_mut();
    assert!(
        !responses.is_empty(),
        "FakeHub::{method} called unexpectedly: no queued response remains"
    );
    responses.remove(0)
}

impl HubClient for FakeHub {
    fn create_client(
        &self,
        _hub_url: &str,
        cloud_token: &str,
        label: &str,
    ) -> std::result::Result<(String, Option<String>), HubClientError> {
        self.labels.borrow_mut().push(label.to_string());
        self.cloud_tokens.borrow_mut().push(cloud_token.to_string());
        take_hub_response(&self.creates, "create_client")
    }

    fn fetch_bypass(
        &self,
        _hub_url: &str,
        cloud_token: &str,
    ) -> std::result::Result<String, HubClientError> {
        self.cloud_tokens.borrow_mut().push(cloud_token.to_string());
        take_hub_response(&self.bypasses, "fetch_bypass")
    }
}

struct FakeBypassReader {
    result: std::result::Result<String, BypassReadError>,
    calls: RefCell<usize>,
}

impl BypassReader for FakeBypassReader {
    fn read(
        &self,
        _vercel_token: &str,
        _project: &str,
    ) -> std::result::Result<String, BypassReadError> {
        *self.calls.borrow_mut() += 1;
        self.result.clone()
    }
}

struct FakePrompt {
    value: String,
    calls: RefCell<usize>,
}

impl SecretPrompt for FakePrompt {
    fn read(&self) -> Result<String> {
        *self.calls.borrow_mut() += 1;
        Ok(self.value.clone())
    }
}

struct FakeDevice {
    hostname: Option<String>,
    device_id: Option<String>,
}

impl DeviceIdentity for FakeDevice {
    fn hostname(&self) -> Option<String> {
        self.hostname.clone()
    }

    fn device_id(&self) -> Result<Option<String>> {
        Ok(self.device_id.clone())
    }
}

#[test]
fn legacy_credentials_provision_without_cloud_and_new_values_win() {
    let args = test_args();
    let hub = FakeHub {
        creates: RefCell::new(Vec::new()),
        bypasses: RefCell::new(Vec::new()),
        labels: RefCell::new(Vec::new()),
        cloud_tokens: RefCell::new(Vec::new()),
    };
    let vercel = FakeBypassReader {
        result: Ok("unused".to_string()),
        calls: RefCell::new(0),
    };
    let prompt = FakePrompt {
        value: "unused".to_string(),
        calls: RefCell::new(0),
    };
    let device = FakeDevice {
        hostname: Some("soundwave".to_string()),
        device_id: None,
    };
    let mut env = FakeEnv::with(&[
        (
            cmcp_core::config::violet_credential_names(TEST_TOKEN_ENV)[1].as_str(),
            "legacy-token",
        ),
        (
            violet_compatibility().legacy_bypass_env.as_str(),
            "legacy-bypass",
        ),
    ]);
    for expected in [
        ("legacy-token", "legacy-bypass"),
        ("new-token", "new-bypass"),
    ] {
        let (_, values) = provision_credentials_with_cloud_token(
            &args, &env, None, &hub, &vercel, &prompt, &device,
        )
        .unwrap();
        assert_eq!(values.token, expected.0);
        assert_eq!(values.bypass, expected.1);
        assert_eq!(EnvState::of(&env, TEST_TOKEN_ENV), EnvState::Set);
        env.0
            .insert(TEST_TOKEN_ENV.to_string(), "new-token".to_string());
        env.0.insert(
            VIOLET_DEFAULT_BYPASS_ENV.to_string(),
            "new-bypass".to_string(),
        );
    }
    assert_eq!(*vercel.calls.borrow(), 0);
    assert_eq!(*prompt.calls.borrow(), 0);
}

#[test]
fn default_refresh_keeps_installed_machine_credentials_under_violet_names() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let c = violet_compatibility();
    let token = format!("{}_LAPTOP", c.legacy_token_prefix);
    let expected = Some((
        "VIOLET_SLACK_TOKEN_LAPTOP".to_string(),
        VIOLET_DEFAULT_BYPASS_ENV.to_string(),
    ));
    let mut config = ProxyConfig::default();
    config.add_server(
        c.retired_server.clone(),
        ServerConfig::Http {
            url: c.legacy_hub_url.clone(),
            auth: Some(format!("env:{token}")),
            headers: HashMap::from([(
                VIOLET_BYPASS_HEADER.into(),
                format!("env:{}", c.legacy_bypass_env),
            )]),
            oauth: false,
        },
    );
    config.save_to(&paths.user_proxy).unwrap();
    assert_eq!(
        existing_machine_env_names(&paths, violet_hub_url()).unwrap(),
        expected
    );
    std::fs::remove_file(&paths.user_proxy).unwrap();
    let path = paths.claude_json.as_deref().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::json!({"mcpServers":{(c.retired_server.as_str()):{"url":c.legacy_hub_url,"headers":{"Authorization":format!("Bearer ${{{token}}}"), VIOLET_BYPASS_HEADER:format!("${{{}}}",c.legacy_bypass_env)}}}}).to_string()).unwrap();
    assert_eq!(
        existing_machine_env_names(&paths, violet_hub_url()).unwrap(),
        expected
    );
    std::fs::remove_file(path).unwrap();
    let path = paths.codex_config.as_deref().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("[mcp_servers.{}]\nurl = {:?}\nbearer_token_env_var = {:?}\nenv_http_headers = {{ {} = {:?} }}\n", c.retired_server, c.legacy_hub_url, token, VIOLET_BYPASS_HEADER, c.legacy_bypass_env)).unwrap();
    assert_eq!(
        existing_machine_env_names(&paths, violet_hub_url()).unwrap(),
        expected
    );
    assert!(
        existing_machine_env_names(&paths, "https://custom.example/mcp")
            .unwrap()
            .is_none()
    );
}

fn legacy_credentials_file(paths: &MachinePaths, keep: &str) -> String {
    let c = violet_compatibility();
    let text = format!(
        "# machine secrets\nexport KEEP='unrelated'\n{keep}export {}_LAPTOP='{FAKE_TOKEN}'\nexport {}='{FAKE_BYPASS}'\n",
        c.legacy_token_prefix, c.legacy_bypass_env
    );
    std::fs::create_dir_all(paths.credentials_file.parent().unwrap()).unwrap();
    std::fs::write(&paths.credentials_file, &text).unwrap();
    text
}

#[test]
fn integrate_renames_legacy_credential_keys_idempotently_without_reporting_values() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    legacy_credentials_file(&paths, "");
    let args = VioletArgs {
        no_harness: true,
        ..test_args()
    };
    let report = run(&args, None, &paths, &ready_env(), &FakeProbe(live_tools())).unwrap();
    assert_eq!(
        report.renamed_credentials,
        ["VIOLET_SLACK_TOKEN_LAPTOP", VIOLET_DEFAULT_BYPASS_ENV]
    );
    assert_eq!(report.credentials, WriteState::Written);
    let renamed = std::fs::read_to_string(&paths.credentials_file).unwrap();
    assert_eq!(
        renamed,
        format!(
            "# machine secrets\nexport KEEP='unrelated'\nexport VIOLET_SLACK_TOKEN_LAPTOP='{FAKE_TOKEN}'\nexport VIOLET_VERCEL_BYPASS='{FAKE_BYPASS}'\n"
        )
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&paths.credentials_file)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    for rendered in [
        serde_json::to_string(&report).unwrap(),
        format!("{report:?}"),
    ] {
        assert!(
            !contains_any(&rendered, &[FAKE_TOKEN, FAKE_BYPASS]),
            "{rendered}"
        );
    }

    let again = run(&args, None, &paths, &ready_env(), &FakeProbe(live_tools())).unwrap();
    assert!(again.renamed_credentials.is_empty());
    assert_eq!(again.credentials, WriteState::Skipped);
    assert_eq!(
        std::fs::read_to_string(&paths.credentials_file).unwrap(),
        renamed
    );
    assert!(
        !serde_json::to_string(&again)
            .unwrap()
            .contains("renamed_credentials")
    );
}

#[test]
fn credential_rename_resolves_both_generations_and_dry_run_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    // A populated canonical key wins; the legacy duplicate is dropped.
    legacy_credentials_file(&paths, "export VIOLET_SLACK_TOKEN_LAPTOP='newer'\n");
    assert_eq!(
        rename_legacy_credentials(&paths.credentials_file, false).unwrap(),
        ["VIOLET_SLACK_TOKEN_LAPTOP", VIOLET_DEFAULT_BYPASS_ENV]
    );
    assert_eq!(
        std::fs::read_to_string(&paths.credentials_file).unwrap(),
        format!(
            "# machine secrets\nexport KEEP='unrelated'\nexport VIOLET_SLACK_TOKEN_LAPTOP='newer'\nexport VIOLET_VERCEL_BYPASS='{FAKE_BYPASS}'\n"
        )
    );
    assert!(
        rename_legacy_credentials(&paths.credentials_file, false)
            .unwrap()
            .is_empty()
    );

    // An empty canonical key would shadow the value it falls back to.
    legacy_credentials_file(&paths, "export VIOLET_SLACK_TOKEN_LAPTOP=''\n");
    rename_legacy_credentials(&paths.credentials_file, false).unwrap();
    assert_eq!(
        std::fs::read_to_string(&paths.credentials_file).unwrap(),
        format!(
            "# machine secrets\nexport KEEP='unrelated'\nexport VIOLET_SLACK_TOKEN_LAPTOP='{FAKE_TOKEN}'\nexport VIOLET_VERCEL_BYPASS='{FAKE_BYPASS}'\n"
        )
    );

    let original = legacy_credentials_file(&paths, "");
    assert_eq!(
        rename_legacy_credentials(&paths.credentials_file, true)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        std::fs::read_to_string(&paths.credentials_file).unwrap(),
        original
    );
    std::fs::remove_file(&paths.credentials_file).unwrap();
    assert!(
        rename_legacy_credentials(&paths.credentials_file, false)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn credentials_upsert_preserves_unrelated_exports_and_profile_uses_login_shell() {
    let dir = tempfile::tempdir().unwrap();
    let credentials = dir.path().join("config").join("credentials.env");
    std::fs::create_dir_all(credentials.parent().unwrap()).unwrap();
    std::fs::write(
        &credentials,
        "export KEEP='unrelated'\nexport VIOLET_VERCEL_BYPASS='old'\n",
    )
    .unwrap();

    write_credentials(
        &credentials,
        "VIOLET_SLACK_TOKEN_SOUNDWAVE",
        FAKE_TOKEN,
        VIOLET_DEFAULT_BYPASS_ENV,
        FAKE_BYPASS,
    )
    .unwrap();
    let written = std::fs::read_to_string(&credentials).unwrap();
    assert!(written.contains("export KEEP='unrelated'"));
    assert!(written.contains(&format!(
        "export VIOLET_SLACK_TOKEN_SOUNDWAVE='{FAKE_TOKEN}'"
    )));
    assert!(written.contains(&format!(
        "export {VIOLET_DEFAULT_BYPASS_ENV}='{FAKE_BYPASS}'"
    )));
    assert_eq!(
        std::fs::metadata(&credentials)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let profile = dir.path().join(".profile");
    ensure_profile_line(&profile, &credentials).unwrap();
    let profile_text = std::fs::read_to_string(&profile).unwrap();
    assert!(profile_text.contains(&profile_source_line(&credentials)));
    assert!(!profile_text.contains(".bashrc"));
}

#[test]
fn provisioning_mints_with_cloud_login_and_hostname_label() {
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        ..test_args()
    };
    let hub = FakeHub {
        creates: RefCell::new(vec![Ok((
            FAKE_TOKEN.to_string(),
            Some(FAKE_BYPASS.to_string()),
        ))]),
        bypasses: RefCell::new(Vec::new()),
        labels: RefCell::new(Vec::new()),
        cloud_tokens: RefCell::new(Vec::new()),
    };
    let vercel = FakeBypassReader {
        result: Err(BypassReadError::InvalidResponse),
        calls: RefCell::new(0),
    };
    let prompt = FakePrompt {
        value: "prompted-secret".to_string(),
        calls: RefCell::new(0),
    };
    let device = FakeDevice {
        hostname: Some("soundwave".to_string()),
        device_id: Some("device-123456".to_string()),
    };

    let (label, values) = provision_credentials_with_cloud_token(
        &args,
        &FakeEnv::with(&[]),
        Some("cloud-bearer"),
        &hub,
        &vercel,
        &prompt,
        &device,
    )
    .unwrap();
    assert_eq!(label, "SOUNDWAVE");
    assert_eq!(values.token, FAKE_TOKEN);
    assert_eq!(values.bypass, FAKE_BYPASS);
    assert_eq!(hub.labels.borrow().as_slice(), &["SOUNDWAVE"]);
    assert_eq!(hub.cloud_tokens.borrow().as_slice(), &["cloud-bearer"]);
    assert_eq!(*vercel.calls.borrow(), 0);
    assert_eq!(*prompt.calls.borrow(), 0);
}

#[test]
fn provisioning_retries_one_taken_label_with_device_suffix() {
    let args = VioletArgs {
        label: Some("Daniel-laptop".to_string()),
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        ..test_args()
    };
    let hub = FakeHub {
        creates: RefCell::new(vec![
            Err(HubClientError::LabelTaken),
            Ok((FAKE_TOKEN.to_string(), Some(FAKE_BYPASS.to_string()))),
        ]),
        bypasses: RefCell::new(Vec::new()),
        labels: RefCell::new(Vec::new()),
        cloud_tokens: RefCell::new(Vec::new()),
    };
    let vercel = FakeBypassReader {
        result: Err(BypassReadError::InvalidResponse),
        calls: RefCell::new(0),
    };
    let prompt = FakePrompt {
        value: "unused".to_string(),
        calls: RefCell::new(0),
    };
    let device = FakeDevice {
        hostname: Some("soundwave".to_string()),
        device_id: Some("abcdef-device".to_string()),
    };

    let (label, _) = provision_credentials_with_cloud_token(
        &args,
        &FakeEnv::with(&[]),
        Some("cloud-bearer"),
        &hub,
        &vercel,
        &prompt,
        &device,
    )
    .unwrap();
    assert_eq!(label, "DANIEL_LAPTOP_abcdef");
    assert_eq!(
        hub.labels.borrow().as_slice(),
        &["DANIEL_LAPTOP", "DANIEL_LAPTOP_abcdef"]
    );
}

#[test]
fn missing_hub_mint_route_fails_closed_without_local_mint() {
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        ..test_args()
    };
    let hub = FakeHub {
        creates: RefCell::new(vec![Err(HubClientError::RouteUnavailable)]),
        bypasses: RefCell::new(Vec::new()),
        labels: RefCell::new(Vec::new()),
        cloud_tokens: RefCell::new(Vec::new()),
    };
    let vercel = FakeBypassReader {
        result: Ok(FAKE_BYPASS.to_string()),
        calls: RefCell::new(0),
    };
    let prompt = FakePrompt {
        value: "prompted-secret".to_string(),
        calls: RefCell::new(0),
    };
    let error = provision_credentials_with_cloud_token(
        &args,
        &FakeEnv::with(&[]),
        Some("cloud-bearer"),
        &hub,
        &vercel,
        &prompt,
        &FakeDevice {
            hostname: Some("soundwave".to_string()),
            device_id: Some("device-123456".to_string()),
        },
    )
    .unwrap_err();
    let rendered = format!("{error:#}");
    assert!(
        rendered.contains("hub route POST /api/clients not available (violet_ps#5)"),
        "{rendered}"
    );
    assert!(!rendered.contains(FAKE_TOKEN));
    assert_eq!(*vercel.calls.borrow(), 0);
    assert_eq!(*prompt.calls.borrow(), 0);
}

#[test]
fn missing_hub_bypass_uses_read_only_vercel_then_hidden_prompt_once() {
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        ..test_args()
    };
    let env = FakeEnv::with(&[
        (TEST_TOKEN_ENV, FAKE_TOKEN),
        ("VERCEL_TOKEN", "vercel-bearer"),
    ]);
    let hub = FakeHub {
        creates: RefCell::new(Vec::new()),
        bypasses: RefCell::new(vec![Err(HubClientError::RouteUnavailable)]),
        labels: RefCell::new(Vec::new()),
        cloud_tokens: RefCell::new(Vec::new()),
    };
    let vercel = FakeBypassReader {
        result: Err(BypassReadError::HttpStatus(404)),
        calls: RefCell::new(0),
    };
    let prompt = FakePrompt {
        value: "prompted-secret".to_string(),
        calls: RefCell::new(0),
    };
    let device = FakeDevice {
        hostname: Some("soundwave".to_string()),
        device_id: Some("device-123456".to_string()),
    };
    let (_, values) = provision_credentials_with_cloud_token(
        &args,
        &env,
        Some("cloud-bearer"),
        &hub,
        &vercel,
        &prompt,
        &device,
    )
    .unwrap();
    assert_eq!(values.bypass, "prompted-secret");
    assert_eq!(*vercel.calls.borrow(), 1);
    assert_eq!(*prompt.calls.borrow(), 1);
}

#[test]
fn integrated_credentials_are_written_and_profile_sourcing_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let args = VioletArgs {
        label: Some("laptop".to_string()),
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..Default::default()
    };
    let env = FakeEnv::with(&[
        ("VIOLET_SLACK_TOKEN_LAPTOP", FAKE_TOKEN),
        (VIOLET_DEFAULT_BYPASS_ENV, FAKE_BYPASS),
    ]);
    let values = CredentialValues {
        token: FAKE_TOKEN.to_string(),
        bypass: FAKE_BYPASS.to_string(),
    };
    let report = run_with_credentials(
        &args,
        None,
        &paths,
        &env,
        &FakeProbe(live_tools()),
        Some(&values),
    )
    .unwrap();
    assert_eq!(report.credentials, WriteState::Written);
    assert_eq!(report.login_profile, WriteState::Written);
    let credentials = std::fs::read_to_string(&paths.credentials_file).unwrap();
    assert!(credentials.contains(FAKE_TOKEN));
    assert!(credentials.contains(FAKE_BYPASS));

    let second = run_with_credentials(
        &args,
        None,
        &paths,
        &env,
        &FakeProbe(live_tools()),
        Some(&values),
    )
    .unwrap();
    assert_eq!(second.credentials, WriteState::AlreadyCurrent);
    assert_eq!(second.login_profile, WriteState::AlreadyCurrent);
}

#[cfg(unix)]
#[test]
fn integrated_credentials_write_through_a_symlinked_login_profile() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let mut paths = paths_in(dir.path());
    let profile_target = dir.path().join("real-profile");
    let profile_link = dir.path().join(".bash_profile");
    std::fs::write(&profile_target, "# operator profile\n").unwrap();
    symlink(&profile_target, &profile_link).unwrap();
    paths.login_profile = Some(profile_link);
    let args = VioletArgs {
        label: Some("laptop".to_string()),
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        no_harness: true,
        ..Default::default()
    };
    let values = CredentialValues {
        token: FAKE_TOKEN.to_string(),
        bypass: FAKE_BYPASS.to_string(),
    };

    let report = run_with_credentials(
        &args,
        None,
        &paths,
        &ready_env(),
        &FakeProbe(live_tools()),
        Some(&values),
    )
    .unwrap();

    assert_eq!(report.login_profile, WriteState::Written);
    assert_eq!(
        report.login_profile_path,
        Some(profile_target.canonicalize().unwrap())
    );
    let written = std::fs::read_to_string(profile_target).unwrap();
    assert!(written.contains(&profile_source_line(&paths.credentials_file)));
}
