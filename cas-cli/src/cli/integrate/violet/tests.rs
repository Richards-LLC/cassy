use std::collections::HashMap;
#[cfg(unix)]
use std::fs;

use crate::cli::integrate::violet::run;
#[cfg(unix)]
use crate::test_env_guard::TestEnvGuard;

use super::*;

mod channel;
mod credentials;
mod project_proxy;

/// A stable, order-independent view of the credential-bearing strings a
/// generated artifact contains. Used by the leak tests.
fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

const FAKE_TOKEN: &str = "xoxb-fake-secret-value-do-not-leak";
const FAKE_BYPASS: &str = "bypass-secret-do-not-leak";
const TEST_LABEL: &str = "SOUNDWAVE";
const TEST_TOKEN_ENV: &str = "VIOLET_SLACK_TOKEN_SOUNDWAVE";

struct FakeEnv(HashMap<String, String>);

impl FakeEnv {
    fn with(pairs: &[(&str, &str)]) -> Self {
        Self(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        )
    }
}

impl EnvLookup for FakeEnv {
    fn get(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}

struct FakeProbe(ProbeOutcome);

impl HubProbe for FakeProbe {
    fn list_tools(&self, _server: &ServerConfig) -> ProbeOutcome {
        self.0.clone()
    }
}

fn live_tools() -> ProbeOutcome {
    ProbeOutcome::Tools {
        // Independent fake tools/list: changing the local allowlist must not
        // silently change what this hub fixture serves.
        tools: ["violet_read", "violet_post", "violet_reconcile_reply"]
            .map(str::to_string)
            .to_vec(),
        schema_problems: Vec::new(),
    }
}

fn paths_in(dir: &Path) -> MachinePaths {
    MachinePaths {
        user_proxy: dir.join("config").join("code-mode-mcp").join("config.toml"),
        claude_json: Some(dir.join("home").join(".claude.json")),
        claude_profiles: Vec::new(),
        codex_config: Some(dir.join("home").join(".codex").join("config.toml")),
        codex_profiles: Vec::new(),
        codex_account_configs: Vec::new(),
        credentials_file: dir
            .join("home")
            .join(".config")
            .join("cas")
            .join("credentials.env"),
        login_profile: Some(dir.join("home").join(".profile")),
    }
}

fn ready_env() -> FakeEnv {
    let mut values = HashMap::new();
    values.insert(TEST_TOKEN_ENV.to_string(), FAKE_TOKEN.to_string());
    values.insert(
        VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        FAKE_BYPASS.to_string(),
    );
    FakeEnv(values)
}

fn test_args() -> VioletArgs {
    VioletArgs {
        label: Some(TEST_LABEL.to_string()),
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        ..Default::default()
    }
}

#[test]
fn hostname_is_the_default_label_and_label_override_is_folded() {
    assert_eq!(resolve_label(None, Some("soundwave")), "SOUNDWAVE");
    assert_eq!(
        resolve_label(Some("Daniel-laptop"), Some("soundwave")),
        "DANIEL_LAPTOP"
    );
}

#[test]
fn label_selects_the_per_machine_bearer_variable() {
    let mut args = test_args();
    assert_eq!(args.resolved_token_env(), TEST_TOKEN_ENV);

    args.label = Some("daniel-laptop".to_string());
    assert_eq!(
        args.resolved_token_env(),
        "VIOLET_SLACK_TOKEN_DANIEL_LAPTOP"
    );

    // An explicit --token-env always wins over a label.
    args.token_env = Some("VIOLET_SLACK_TOKEN_CI".to_string());
    assert_eq!(args.resolved_token_env(), "VIOLET_SLACK_TOKEN_CI");
}

#[test]
fn non_interactive_run_writes_env_reference_only_artifacts_and_prints_the_tool_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let args = VioletArgs {
        label: Some("laptop".to_string()),
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        ..Default::default()
    };
    let env = FakeEnv::with(&[
        ("VIOLET_SLACK_TOKEN_LAPTOP", FAKE_TOKEN),
        (VIOLET_DEFAULT_BYPASS_ENV, FAKE_BYPASS),
    ]);

    let mut old = ProxyConfig::default();
    old.ensure_violet_registration(&args.url, "VIOLET_SLACK_TOKEN_LAPTOP", &args.bypass_env);
    old.allowlist
        .retain(|route| route.tool != "violet_reconcile_reply");
    old.save_to(&paths.user_proxy).unwrap();
    let before = doctor_row(None, &paths, &env, &FakeProbe(live_tools()));
    assert_eq!(before.severity, DoctorSeverity::Error, "{before:?}");

    let report = run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();
    assert!(report.is_green(), "{report:?}");
    assert_eq!(report.registration, WriteState::Written);
    assert_eq!(report.allowlist, VIOLET_TOOLS);
    assert_eq!(report.token_env, "VIOLET_SLACK_TOKEN_LAPTOP");
    assert_eq!(report.token_env_state, EnvState::Set);
    assert_eq!(report.remedy, None);
    assert_eq!(
        report.probe,
        ProbeOutcome::Tools {
            tools: ["violet_read", "violet_post", "violet_reconcile_reply"]
                .map(str::to_string)
                .to_vec(),
            schema_problems: Vec::new(),
        }
    );
    assert!(
        report
            .harnesses
            .iter()
            .all(|h| h.state == WriteState::Written),
        "{:?}",
        report.harnesses
    );

    // Every artifact names variables and holds no value.
    let secrets = [FAKE_TOKEN, FAKE_BYPASS];
    for path in [
        paths.user_proxy.clone(),
        paths.claude_json.clone().unwrap(),
        paths.codex_config.clone().unwrap(),
    ] {
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(
            !contains_any(&written, &secrets),
            "{} leaked a credential value",
            path.display()
        );
        assert!(written.contains("VIOLET_SLACK_TOKEN_LAPTOP"), "{written}");
    }
    // …and neither does the report that becomes terminal/JSON output.
    let rendered = serde_json::to_string(&report).unwrap();
    assert!(!contains_any(&rendered, &secrets));

    // Idempotent: a second run rewrites nothing.
    let second = run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();
    assert_eq!(second.registration, WriteState::AlreadyCurrent);
    assert!(second.is_green(), "{second:?}");
    let after = doctor_row(None, &paths, &env, &FakeProbe(live_tools()));
    assert_eq!(after.severity, DoctorSeverity::Ok, "{after:?}");
    assert!(
        second
            .harnesses
            .iter()
            .all(|h| h.state == WriteState::AlreadyCurrent),
        "{:?}",
        second.harnesses
    );
}

#[test]
fn missing_variable_names_the_variable_and_the_file_without_probing() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        ..test_args()
    };
    let mut values = HashMap::new();
    values.insert(TEST_TOKEN_ENV.to_string(), "   ".to_string());
    let env = FakeEnv(values);

    let report = run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();
    assert!(!report.is_green());
    assert_eq!(report.token_env_state, EnvState::Empty);
    assert_eq!(report.bypass_env_state, EnvState::Unset);
    // The probe is never attempted with a known-bad credential.
    assert!(matches!(report.probe, ProbeOutcome::Skipped { .. }));
    let remedy = report.remedy.unwrap();
    assert!(remedy.contains(TEST_TOKEN_ENV), "{remedy}");
    assert!(remedy.contains("set but empty"), "{remedy}");
    assert!(remedy.contains(VIOLET_DEFAULT_BYPASS_ENV), "{remedy}");
    assert!(remedy.contains("credentials file"), "{remedy}");
    // The registration is still written, so the fix is a one-line edit.
    assert_eq!(report.registration, WriteState::Written);
}

#[test]
fn unauthorized_probe_reports_redacted_header_state_and_a_mint_remedy() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        ..test_args()
    };

    let report = run(
        &args,
        None,
        &paths,
        &ready_env(),
        &FakeProbe(ProbeOutcome::Unauthorized),
    )
    .unwrap();
    assert!(!report.is_green());
    let remedy = report.remedy.unwrap();
    assert!(remedy.contains("401"), "{remedy}");
    assert!(remedy.contains("Bearer <set>"), "{remedy}");
    assert!(!remedy.contains(FAKE_TOKEN));
}

#[test]
fn dry_run_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        dry_run: true,
        ..test_args()
    };
    let report = run(&args, None, &paths, &ready_env(), &FakeProbe(live_tools())).unwrap();
    assert_eq!(report.registration, WriteState::Planned);
    assert!(!paths.user_proxy.exists());
    assert!(!paths.claude_json.unwrap().exists());
    assert!(!paths.codex_config.unwrap().exists());
}

#[cfg(unix)]
#[test]
fn codex_registration_preserves_unrelated_configuration() {
    use crate::accounts::Provider;
    use std::os::unix::fs::symlink;
    let original = "# operator comment worth keeping\nmodel = \"gpt-5\"\n\n[mcp_servers.other]\ncommand = \"other-mcp\"\n";
    let mut env = TestEnvGuard::temp_home();
    let fixture_root = env.home().to_path_buf();
    for mode in ["foreign", "registered", "explicit", "none", "malformed"] {
        let home = fixture_root.join(mode);
        fs::create_dir_all(&home).unwrap();
        env.set("HOME", &home);
        env.remove("CODEX_HOME");
        env.set("XDG_CONFIG_HOME", home.join(".config"));
        env.set("CAS_CREDENTIALS_FILE", home.join("credentials.env"));
        env.set("SHELL", "/bin/bash");
        env.set(TEST_TOKEN_ENV, FAKE_TOKEN);
        env.set(VIOLET_DEFAULT_BYPASS_ENV, FAKE_BYPASS);
        env.set_current_dir(&home);
        let base = Provider::Codex.base_dir(&home).join("config.toml");
        let mut expected = Vec::new();
        if mode != "none" {
            fs::create_dir_all(base.parent().unwrap()).unwrap();
            fs::write(&base, original).unwrap();
            for name in [".codex-a@example.com", ".codex-b@example.com"] {
                let account = home.join(name);
                fs::create_dir_all(&account).unwrap();
                fs::write(account.join("auth.json"), "{}").unwrap();
                if mode == "malformed" {
                    fs::write(
                        account.join("config.toml"),
                        if name == ".codex-a@example.com" {
                            "[broken\n"
                        } else {
                            original
                        },
                    )
                    .unwrap();
                } else {
                    symlink(&base, account.join("config.toml")).unwrap();
                }
                expected.push(account.join("config.toml"));
            }
        }
        if matches!(mode, "explicit" | "foreign") {
            let selected = home.join("selected-codex");
            fs::create_dir_all(&selected).unwrap();
            if mode == "foreign" {
                let foreign = home.join("foreign.toml");
                fs::write(&foreign, original).unwrap();
                symlink(&foreign, selected.join("config.toml")).unwrap();
            } else {
                fs::write(selected.join("config.toml"), original).unwrap();
            }
            env.set("CODEX_HOME", &selected);
            expected = vec![selected.join("config.toml")];
        }
        let args = VioletArgs {
            skip_verify: true,
            token_env: Some(TEST_TOKEN_ENV.into()),
            ..test_args()
        };
        let paths = MachinePaths::from_env(&ProcessEnv).unwrap();
        if mode == "malformed" {
            assert!(
                existing_machine_env_names(&paths, &args.url).is_ok(),
                "one malformed account must not abort credential lookup"
            );
        }
        if mode == "registered" {
            let no_harness = run(
                &VioletArgs {
                    no_harness: true,
                    ..args.clone()
                },
                None,
                &paths,
                &ProcessEnv,
                &FakeProbe(live_tools()),
            )
            .unwrap();
            let skipped: Vec<_> = no_harness
                .harnesses
                .iter()
                .filter(|entry| entry.harness == "codex")
                .collect();
            assert_eq!(skipped.len(), 2, "{skipped:?}");
            for ((entry, account), config) in skipped.iter().zip(["a", "b"]).zip(&expected) {
                assert_eq!(entry.state, WriteState::Skipped);
                assert_eq!(entry.path.as_deref(), Some(config.as_path()));
                let note = entry.note.as_deref().unwrap_or_default();
                assert!(note.contains("--no-harness"), "{entry:?}");
                assert!(
                    note.contains(&format!(".codex-{account}@example.com")),
                    "{entry:?}"
                );
            }
            assert_eq!(fs::read_to_string(&base).unwrap(), original);
        }
        let report = run(&args, None, &paths, &ProcessEnv, &FakeProbe(live_tools())).unwrap();
        assert!(
            !home.join(".codex").exists(),
            "{mode}: recreated retired default home"
        );
        if mode == "foreign" {
            let foreign_after = fs::read_to_string(home.join("foreign.toml")).unwrap();
            assert_eq!(
                foreign_after, original,
                "arbitrary config symlink target was changed"
            );
            assert!(
                report.harnesses.iter().any(|entry| entry.harness == "codex"
                    && entry.state == WriteState::Skipped
                    && entry
                        .note
                        .as_deref()
                        .unwrap_or_default()
                        .contains("not a regular file")),
                "{:?}",
                report.harnesses
            );
            assert!(
                fs::symlink_metadata(home.join("selected-codex/config.toml"))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            continue;
        }
        if mode == "none" {
            assert!(
                report.harnesses.iter().any(|entry| entry.harness == "codex"
                    && entry.path.is_none()
                    && entry.state == WriteState::Skipped
                    && entry.note.as_deref() == Some("no account")),
                "{:?}",
                report.harnesses
            );
            continue;
        }
        if mode == "malformed" {
            let bad = &expected[0];
            let healthy = &expected[1];
            // pin: a skipped malformed account config must remain byte-for-byte untouched.
            assert_eq!(fs::read_to_string(bad).unwrap(), "[broken\n");
            // pin: healthy accounts must receive Codex's named Violet table.
            assert!(
                fs::read_to_string(healthy)
                    .unwrap()
                    .contains("[mcp_servers.violet]")
            );
            let skipped = report
                .harnesses
                .iter()
                .find(|entry| {
                    entry.harness == "codex" && entry.path.as_deref() == Some(bad.as_path())
                })
                .unwrap();
            assert_eq!(skipped.state, WriteState::Skipped);
            let note = skipped.note.as_deref().unwrap_or_default();
            assert!(note.contains("warning"), "{skipped:?}");
            assert!(note.contains(".codex-a@example.com"), "{skipped:?}");
            continue;
        }
        if mode == "registered" {
            let codex: Vec<_> = report
                .harnesses
                .iter()
                .filter(|entry| entry.harness == "codex")
                .collect();
            assert_eq!(codex.len(), 2, "{codex:?}");
            for (entry, account) in codex.iter().zip(["a", "b"]) {
                assert_eq!(entry.path.as_deref(), Some(base.as_path()));
                let note = entry.note.as_deref().unwrap_or_default();
                assert!(
                    note.contains(&format!(".codex-{account}@example.com")),
                    "{entry:?}"
                );
            }
            assert!(
                codex[0]
                    .note
                    .as_deref()
                    .unwrap()
                    .contains(&base.display().to_string())
            );
            assert!(
                !codex[1]
                    .note
                    .as_deref()
                    .unwrap()
                    .contains(&base.display().to_string())
            );
        }
        for config in expected {
            let written = fs::read_to_string(&config).unwrap();
            assert!(
                written.contains("# operator comment worth keeping"),
                "{mode}: {written}"
            );
            assert!(written.contains("[mcp_servers.other]"), "{mode}: {written}");
            let parsed: toml::Value = toml::from_str(&written).unwrap();
            assert_eq!(
                parsed["mcp_servers"]["violet"]["bearer_token_env_var"].as_str(),
                Some(TEST_TOKEN_ENV),
                "{mode}: {written}"
            );
            assert_eq!(
                parsed["mcp_servers"]["violet"]["env_http_headers"][VIOLET_BYPASS_HEADER].as_str(),
                Some(VIOLET_DEFAULT_BYPASS_ENV)
            );
            assert!(!written.contains(FAKE_TOKEN));
        }
        assert!(
            crate::accounts::drift(Provider::Codex, &home)
                .unwrap()
                .is_empty(),
            "{mode}: integration broke linked account config"
        );
        if mode == "explicit" {
            // pin: explicit CODEX_HOME must leave other account configurations byte-for-byte unchanged.
            assert_eq!(
                fs::read_to_string(&base).unwrap(),
                original,
                "explicit selection changed other registered homes"
            );
        }
    }
}

#[test]
fn claude_registration_preserves_unrelated_keys() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let claude = paths.claude_json.clone().unwrap();
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    std::fs::write(
        &claude,
        r#"{"numStartups":42,"projects":{"/tmp/x":{"allowedTools":[]}},
            "mcpServers":{"playwright":{"type":"stdio","command":"npx"}}}"#,
    )
    .unwrap();

    let args = VioletArgs {
        bypass_env: VIOLET_DEFAULT_BYPASS_ENV.to_string(),
        url: violet_hub_url().to_string(),
        ..test_args()
    };
    run(&args, None, &paths, &ready_env(), &FakeProbe(live_tools())).unwrap();

    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&claude).unwrap()).unwrap();
    assert_eq!(written["numStartups"], 42);
    assert!(written["projects"]["/tmp/x"].is_object());
    assert_eq!(written["mcpServers"]["playwright"]["command"], "npx");
    assert_eq!(
        written["mcpServers"]["violet"]["headers"]["Authorization"],
        format!("Bearer ${{{TEST_TOKEN_ENV}}}")
    );
}

/// GH #1164 part 2: "already current" is a structural claim. Each
/// claude-code entry now carries the authenticated tools/list verdict, so
/// a rejected bearer is never reported as merely current.
#[test]
fn claude_code_entries_carry_the_authenticated_tools_list_verdict_gh_1164() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths_in(dir.path());
    let env = ready_env();
    let args = test_args();
    run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();

    let verified = run(&args, None, &paths, &env, &FakeProbe(live_tools())).unwrap();
    let claude = verified
        .harnesses
        .iter()
        .find(|h| h.harness == "claude-code")
        .unwrap();
    assert_eq!(claude.state, WriteState::AlreadyCurrent);
    let note = claude.note.clone().unwrap_or_default();
    assert!(
        note.contains("authenticated tools/list: 3 tool(s)"),
        "{claude:?}"
    );

    let rejected = run(
        &args,
        None,
        &paths,
        &env,
        &FakeProbe(ProbeOutcome::Unauthorized),
    )
    .unwrap();
    let claude = rejected
        .harnesses
        .iter()
        .find(|h| h.harness == "claude-code")
        .unwrap();
    let note = claude.note.clone().unwrap_or_default();
    assert!(note.contains("rejected"), "{claude:?}");
    assert!(note.contains("401"), "{claude:?}");
    assert!(note.contains(TEST_TOKEN_ENV), "{claude:?}");
}

/// Other Claude account profiles on the machine that already register the
/// hub are reconciled too: a literal bearer or legacy credential references (which
/// now expand to empty) are rewritten with env references. A profile that
/// never registered the hub is left byte-for-byte alone.
#[test]
fn sibling_claude_profiles_with_stale_violet_entries_are_rewritten_gh_1164() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let legacy = home.join(".claude-alt").join(".claude.json");
    let literal = home.join(".claude-work").join(".claude.json");
    let untouched = home.join(".claude-empty").join(".claude.json");
    let contract = violet_compatibility();
    let legacy_token = format!("{}_CASSY_PROXY", contract.legacy_token_prefix);
    let legacy_bypass = contract.legacy_bypass_env.clone();
    for (path, body) in [
        (
            &legacy,
            serde_json::json!({
                "numStartups": 3,
                "mcpServers": {VIOLET_SERVER: {"type": "http", "url": violet_hub_url(), "headers": {
                    "Authorization": format!("Bearer ${{{legacy_token}}}"),
                    VIOLET_BYPASS_HEADER: format!("${{{legacy_bypass}}}"),
                }}},
            })
            .to_string(),
        ),
        (
            &literal,
            serde_json::json!({
                "mcpServers": {VIOLET_SERVER: {"type": "http", "url": violet_hub_url(), "headers": {
                    "Authorization": "Bearer xoxb-revoked-literal",
                    VIOLET_BYPASS_HEADER: format!("${{{legacy_bypass}}}"),
                }}},
            })
            .to_string(),
        ),
        (
            &untouched,
            r#"{"mcpServers": {"other": {"type": "http", "url": "https://x"}}}"#.to_string(),
        ),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let untouched_before = std::fs::read_to_string(&untouched).unwrap();

    let mut paths = paths_in(dir.path());
    paths.claude_profiles = discover_claude_profiles(&home, paths.claude_json.as_deref());
    assert_eq!(
        paths.claude_profiles,
        vec![legacy.clone(), untouched.clone(), literal.clone()]
    );
    let env = ready_env();
    let report = run(&test_args(), None, &paths, &env, &FakeProbe(live_tools())).unwrap();

    for (path, reason) in [
        (&legacy, "legacy credential references"),
        (&literal, "literal bearer"),
    ] {
        let entry = report
            .harnesses
            .iter()
            .find(|h| h.path.as_deref() == Some(path.as_path()))
            .unwrap_or_else(|| panic!("{} not reported: {:?}", path.display(), report.harnesses));
        assert_eq!(entry.state, WriteState::Written, "{entry:?}");
        assert!(
            entry.note.as_deref().unwrap_or_default().contains(reason),
            "{entry:?}"
        );
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let headers = &written["mcpServers"][VIOLET_SERVER]["headers"];
        assert_eq!(
            headers["Authorization"],
            format!("Bearer ${{{TEST_TOKEN_ENV}}}")
        );
        assert_eq!(
            headers[VIOLET_BYPASS_HEADER],
            format!("${{{VIOLET_DEFAULT_BYPASS_ENV}}}")
        );
        assert!(
            !std::fs::read_to_string(path)
                .unwrap()
                .contains("xoxb-revoked-literal")
        );
    }
    // Unrelated keys survive the rewrite.
    let legacy_doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&legacy).unwrap()).unwrap();
    assert_eq!(legacy_doc["numStartups"], 3);
    assert!(
        !report
            .harnesses
            .iter()
            .any(|h| h.path.as_deref() == Some(untouched.as_path())),
        "{:?}",
        report.harnesses
    );
    assert_eq!(
        std::fs::read_to_string(&untouched).unwrap(),
        untouched_before
    );
}
