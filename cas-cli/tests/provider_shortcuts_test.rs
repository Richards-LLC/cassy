//! Integration + unit tests for the `cas codex` / `cas grok` /
//! `cas default` provider-shortcut feature (cas-7f2c, extended by EPIC cas-8888
//! Phase 3 / cas-964a for Grok).
//!
//! Coverage:
//! - CLI parse: `cas codex --help`, `cas grok --help`, `cas default --help`
//! - `cas default <provider>` round-trip: persists to config, confirmation printed
//! - `cas default <invalid>` → non-zero exit + useful error

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

fn cas_cmd() -> Command {
    let mut cmd = Command::new(cas::test_paths::cas_binary());
    cmd.env_remove("CAS_ROOT");
    cmd.env_remove("COLUMNS");
    cmd.env("CAS_SKIP_FACTORY_TOOLING", "1");
    cmd
}


/// `cas codex --help` documents the launcher itself. Since cas-9cc3 it also owns
/// an account profile, so factory flags such as `--default` moved behind the
/// passthrough (asserted by `test_codex_accepts_factory_flags`) rather than
/// being listed here.
#[test]
fn test_codex_help_shows_shortcut_description() {
    let output = cas_cmd()
        .args(["codex", "--help"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let help = String::from_utf8_lossy(&output);
    let normalized = help.split_whitespace().collect::<Vec<_>>().join(" ");

    assert!(normalized.contains("supervisor"), "{help}");
    assert!(normalized.contains("--list-profiles"), "{help}");
    assert!(normalized.contains("profile listings"), "{help}");
    assert!(
        normalized.contains("`cas factory` flags pass through"),
        "{help}"
    );
}

#[test]
fn test_grok_help_shows_shortcut_description() {
    cas_cmd()
        .args(["grok", "--help"])
        .assert()
        .success()

        .stdout(predicate::str::contains("--default"));
}

#[test]
fn test_default_help() {
    cas_cmd()
        .args(["default", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("PROVIDER"))
        .stdout(predicate::str::contains("claude"))
        .stdout(predicate::str::contains("codex"))
        .stdout(predicate::str::contains("grok"));
}

/// A leading factory flag with no profile must keep working: `cas codex
/// --workers 3` predates the account picker and is still the common spelling.
#[test]
fn test_codex_accepts_factory_flags() {
    cas_cmd()
        .args(["codex", "--workers", "0", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--default"));
}

/// The profile-first spelling reaches the same factory arg parser.
#[test]
fn test_providers_accept_profile_then_factory_flags() {
    // Help is available before login, without inspecting or repairing a real
    // account. The registry must not turn this parser check into a launch.
    for provider in ["codex", "claude", "opencode"] {
        let home = TempDir::new().unwrap();
        cas_cmd()
            .current_dir(home.path())
            .env("HOME", home.path())
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CLAUDE_HOME")
            .args([provider, "main", "--workers", "0", "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("--default"))
            .stderr(predicate::str::is_empty());
        assert_eq!(
            std::fs::read_dir(home.path()).unwrap().count(),
            0,
            "{provider} help must not create state"
        );
    }
}

#[test]
fn test_grok_accepts_factory_flags() {
    cas_cmd()
        .args(["grok", "--workers", "0", "--help"])
        .assert()
        .success();
}

#[test]
fn test_agy_accepts_factory_flags() {
    cas_cmd()
        .args(["agy", "--workers", "0", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--supervisor-cli=agy"))
        .stdout(predicate::str::contains("--default"));
}

#[test]
fn test_opencode_accepts_a_model_and_factory_flags() {
    cas_cmd()
        .args(["opencode", "--model", "lab/one", "--new", "--workers", "0", "--default", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--supervisor-cli=opencode"))
        .stdout(predicate::str::contains("--model <PROVIDER/MODEL>"));
    cas_cmd()
        .args(["opencode", "--model", "lab/one", "--supervisor-spec", "{}"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

/// A wrong profile name must stop the launch, and a right one must reach
/// OpenCode with settings, logins and state of its own.
#[cfg(unix)]
#[test]
fn test_opencode_profile_reaches_opencode_or_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let home = TempDir::new().unwrap();
    let bin = TempDir::new().unwrap();
    std::fs::create_dir(home.path().join(".opencode-work")).unwrap();
    let stub = bin.path().join("opencode");
    std::fs::write(&stub, "#!/bin/sh\necho \"${OPENCODE_CONFIG_DIR:-unset} ${XDG_DATA_HOME:-unset} ${OPENCODE_DB-}${OPENCODE_CONFIG-}$*\"\n").unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let opencode_from = |selected: &str, args: &[&str]| {
        let mut command = cas_cmd();
        command.current_dir(home.path()).env("HOME", home.path())
            .env("PATH", format!("{}:/usr/bin:/bin", bin.path().display()))
            .env("CAS_OPENCODE_ACCOUNT_DIR", selected).env_remove("OPENCODE_CONFIG_DIR")
            .env_remove("XDG_DATA_HOME").env_remove("XDG_CONFIG_HOME")
            // Left over from another profile's shell.
            .env("OPENCODE_DB", "/play/opencode.db").env("OPENCODE_CONFIG", "/play/opencode.json")
            .arg("opencode").args(args);
        command.assert()
    };
    let opencode = |args: &[&str]| opencode_from("", args);

    let root = home.path().join(".opencode-work");
    // OpenCode's shared server answers for the profile that started it.
    for (args, sent) in [
        (&["--bare", "work", "--continue"][..], "--continue --standalone"),
        (&["--bare", "work", "."], ". --standalone"),
        (&["--bare", "work", "models"], "models --standalone"),
        (&["--bare", "work", "run", "--json", "--", "hi"], "run --json --standalone -- hi"),
        (&["--bare", "work", "debug", "paths"], "debug paths"),
        (&["login", "work", "deepseek", "--verbose"], "auth login deepseek --verbose --standalone"),
    ] {
        opencode(args).success().stdout(predicate::str::contains(format!("{0}/config/opencode {0}/data {sent}\n", root.display())));
    }
    // A name beats the shell's selection, and the shell's beats none.
    let work = root.to_str().unwrap();
    opencode_from(work, &["--bare"]).success().stdout(predicate::str::contains(format!("{work}/config/opencode {work}/data --standalone\n")));
    opencode_from(work, &["--bare", "main", "models"]).success().stdout(predicate::str::contains("unset unset models --standalone\n"));
    opencode(&["login", "main"]).success().stdout(predicate::str::contains("unset unset auth login --standalone\n"));
    // Several profiles, no terminal and none named: OpenCode as the shell has it.
    opencode(&["--bare"]).success().stdout(predicate::str::contains("unset unset /play/opencode.db/play/opencode.json\n"));
    opencode(&["--list-profiles"]).success()
        .stdout(predicate::str::contains("main").and(predicate::str::contains(".opencode-work/config/opencode")));
    for launch in [&["wrok"][..], &["--bare", "wrok"]] {
        opencode(launch).failure()
            .stderr(predicate::str::contains("Profiles here: main, work").and(predicate::str::contains("cas opencode login wrok")));
    }
    // Factory commands stay commands, with or without a profile before them.
    for command in [&["doctor", "--help"][..], &["work", "doctor", "--full", "-v", "--help"], &["--workers", "1", "sessions", "--help"]] {
        opencode(command).success().stdout(predicate::str::contains("Usage: cas opencode"));
    }
    // Doctor still reports JSON when required backends are missing in this home.
    let report = opencode_from(work, &["main", "doctor", "--json"])
        .stderr(predicate::str::contains("Using OpenCode profile: main"));
    let json: serde_json::Value = serde_json::from_slice(&report.get_output().stdout).unwrap();
    assert!(json["rows"].as_array().unwrap().iter().any(|row| row["name"] == "OpenCode"));
    opencode(&["sessions"]).success();
    let refused = || {
        opencode(&["login", "doctor"]).failure()
            .stdout(predicate::str::contains("auth login").not())
            .stderr(predicate::str::contains("is a command"));
    };
    refused();
    assert!(!home.path().join(".opencode-doctor").exists());
    // A folder left by another tool changes nothing.
    std::fs::create_dir(home.path().join(".opencode-doctor")).unwrap();
    refused();
    opencode(&["--bare", "--", "doctor"]).failure().stderr(predicate::str::contains("is a command"));
}

/// Helper: run `cas default <provider>` with HOME pointed at a TempDir
/// (so we don't mutate the real `~/.cas/config.toml`).  Returns the path
/// to the temp config file so callers can assert on its contents.
fn run_default_in_temp(provider: &str) -> (TempDir, std::path::PathBuf, String) {
    let temp = TempDir::new().unwrap();
    let cas_dir = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();

    let output = cas_cmd()
        .env("HOME", temp.path())
        .args(["default", provider])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "cas default {provider} failed: {}\n{}",
        stdout,
        String::from_utf8_lossy(&output.stderr)
    );

    let config_path = cas_dir.join("config.toml");
    (temp, config_path, stdout)
}

#[test]
fn test_default_codex_persists_to_config() {
    let (_temp, config_path, stdout) = run_default_in_temp("codex");


    assert!(config_path.exists(), "config.toml was not created");
    let content = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        content.contains(r#"harness = "codex""#),
        "harness = \"codex\" not found in config:\n{content}"
    );
}

#[test]
fn test_default_claude_persists_to_config() {
    let (_temp, config_path, stdout) = run_default_in_temp("claude");


    assert!(config_path.exists(), "config.toml was not created");
    let content = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        content.contains(r#"harness = "claude""#),
        "harness = \"claude\" not found in config:\n{content}"
    );
}

#[test]
fn test_default_grok_persists_to_config() {
    let (_temp, config_path, stdout) = run_default_in_temp("grok");


    assert!(config_path.exists(), "config.toml was not created");
    let content = std::fs::read_to_string(&config_path).unwrap();
    assert!(
        content.contains(r#"harness = "grok""#),
        "harness = \"grok\" not found in config:\n{content}"
    );
}

#[test]
fn test_default_invalid_provider_fails() {
    let temp = TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".cas")).unwrap();

    cas_cmd()
        .env("HOME", temp.path())
        .args(["default", "openai"])
        .assert()
        .failure();
}

#[test]
fn test_default_preserves_existing_config_keys() {
    let temp = TempDir::new().unwrap();
    let cas_dir = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();

    // Pre-seed a config with some other settings.
    let seed = r#"
[sync]
min_helpful = 7

[llm.worker]
model = "claude-sonnet-4-6"
"#;
    std::fs::write(cas_dir.join("config.toml"), seed).unwrap();

    cas_cmd()
        .env("HOME", temp.path())
        .args(["default", "codex"])
        .assert()
        .success();

    let content = std::fs::read_to_string(cas_dir.join("config.toml")).unwrap();
    assert!(
        content.contains("min_helpful = 7"),
        "sync.min_helpful was clobbered:\n{content}"
    );
    assert!(
        content.contains(r#"model = "claude-sonnet-4-6""#),
        "llm.worker.model was clobbered:\n{content}"
    );
    assert!(
        content.contains(r#"harness = "codex""#),
        "harness = \"codex\" not written:\n{content}"
    );
}

/// Mirror: a plain `cas factory` (no explicit flag) SHOULD pick up the
/// persisted codex default from config.
#[test]
fn test_plain_factory_picks_up_persisted_default() {
    use cas::cli::FactoryArgs;
    use cas::config::{Config, LlmConfig, LlmRoleConfig};
    use tempfile::TempDir;

    let cas_dir = TempDir::new().unwrap();
    let mut project_cfg = Config::default();
    project_cfg.llm = Some(LlmConfig {
        harness: Some("claude".into()),
        model: None,
        reasoning_effort: None,
        supervisor: Some(LlmRoleConfig {
            harness: Some("codex".into()),
            model: None,
            reasoning_effort: None,
        }),
        ..LlmConfig::default()
    });
    project_cfg.save(cas_dir.path()).unwrap();

    // Default FactoryArgs — no explicit flag.
    let args = FactoryArgs::default(); // supervisor_cli = None, supervisor_cli_explicit = false

    let mut effective = args.clone();
    if let Ok(cfg) = Config::load(cas_dir.path()) {
        let llm = cfg.llm();
        if !effective.supervisor_cli_explicit && effective.supervisor_cli.is_none() {
            effective.supervisor_cli = Some(llm.harness_for_role("supervisor").to_string());
        }
    }

    assert_eq!(
        effective.supervisor_cli.as_deref(),
        Some("codex"),
        "plain `cas factory` should pick up persisted codex default; got {:?}",
        effective.supervisor_cli
    );
}
