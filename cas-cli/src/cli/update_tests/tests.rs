use crate::cli::hub::HubRestartOutcome;
use crate::cli::update::*;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::{Mutex, OnceLock};
use std::thread;

use crate::cli::Cli;
use crate::ui::components::{Formatter, OutputMode, Verdict};

#[path = "binary_update.rs"]
mod binary_update;
#[path = "managed_files.rs"]
mod managed_files;
#[path = "refresh_projects.rs"]
mod refresh_projects;

/// Create a directory that looks exactly like an initialized Cassy project:
/// a `.cas/` directory holding a `cas.db` file.
fn make_project(root: &Path) {
    let cas_root = root.join(".cas");
    std::fs::create_dir_all(&cas_root).expect("create fixture .cas directory");
    std::fs::write(cas_root.join("cas.db"), b"").expect("create fixture store");
    std::fs::write(
        cas_root.join("config.toml"),
        format!("[project]\ncanonical_id = {:?}\n", root.file_name().unwrap().to_string_lossy()),
    )
    .expect("pin fixture identity");
}

fn update_test_args() -> UpdateArgs {
    UpdateArgs {
        check: false,
        version: Some("9.9.9".to_owned()),
        yes: false,
        schema_only: false,
        sync: false,
        user: false,
        dry_run: false,
        keep_backup: false,
        all_projects: false,
        register: None,
        post_swap: false,
        from: None,
        refresh_receipt: None,
        render_fixture: None,
        refresh_project: None,
        project_receipt: None,
    }
}

fn update_test_cli(json: bool) -> Cli {
    Cli {
        json,
        full: false,
        verbose: false,
        command: None,
    }
}

#[cfg(unix)]
fn update_output_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn render_plain_at(width: u16, render: impl FnOnce(&mut Formatter<'_>) -> std::io::Result<()>) -> String {
    let mut bytes = Vec::new();
    {
        let mut fmt = Formatter::new(
            &mut bytes,
            OutputMode::Plain,
            crate::ui::theme::ActiveTheme::default_dark(),
            width,
        );
        render(&mut fmt).expect("render");
    }
    String::from_utf8(bytes).expect("utf-8")
}

// One real Git repo carries the seven downstream drift shapes from cas-6718.
fn cas_6718_git(project: &Path, args: &[&str]) -> String {
    let output = crate::bounded_process::Command::new("git")
        .arg("-C")
        .arg(project)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn cas_6718_drifted_project(home: &Path) -> PathBuf {
    let project = home.join("drifted");
    crate::store::init_cas_dir(&project).unwrap();
    for (path, body) in [
        (".gitignore", ".cas/\nuser-output/\n"),
        (
            "CLAUDE.md",
            "Project instructions stay.\n\n<!-- CAS:BEGIN - This section is managed by CAS. Do not edit manually. -->\nold Cassy instructions\n<!-- CAS:END -->\n",
        ),
        (".claude/settings.json", "{\"theme\":\"project\"}\n"),
        (
            ".codex/config.toml",
            "# Project Codex preferences\nmodel = 'fixture-model'\n",
        ),
        (
            ".claude/skills/cas/SKILL.md",
            "---\nname: cas\nmanaged_by: cas\n---\nLegacy Cassy skill\n",
        ),
        (
            ".claude/agents/code-reviewer.md",
            "---\nmanaged_by: cas\n---\nRetired Cassy agent\n",
        ),
        (
            ".claude/workflows/cas-code-review.js",
            "// managed_by: cas\n// retired\n",
        ),
        (
            ".codex/hooks.json",
            r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"echo project-codex-hook"},{"type":"command","command":"cas hook PreToolUse"}]}]}}"#,
        ),
        ("README.md", "Project content\n"),
        (
            ".claude/skills/cas-personal/SKILL.md",
            "---\nname: personal-project-skill\n---\nProject-owned skill\n",
        ),
    ] {
        let path = project.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let builtin = crate::builtins::BUILTIN_SKILLS
        .iter()
        .find(|f| f.path == "skills/cas-writing-tests/SKILL.md")
        .unwrap();
    let path = project.join(".claude").join(builtin.path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, builtin.content).unwrap();
    // A prior legitimate sync may have refreshed a still-tracked projection.
    let store = crate::store::open_rule_store(&project.join(".cas")).unwrap();
    let mut rule = crate::types::Rule::new("rule-fixture".into(), "Previous source content".into());
    rule.status = crate::types::RuleStatus::Proven;
    rule.helpful_count = 1;
    store.add(&rule).unwrap();
    let syncer = crate::sync::Syncer::with_defaults(&project);
    syncer.sync_rule(&rule).unwrap();
    cas_6718_git(&project, &["init", "-q"]);
    cas_6718_git(
        &project,
        &["config", "user.email", "fixture@example.invalid"],
    );
    cas_6718_git(&project, &["config", "user.name", "Fixture"]);
    cas_6718_git(&project, &["add", "."]);
    cas_6718_git(&project, &["commit", "-qm", "project baseline"]);
    cas_6718_git(&project, &["branch", "-M", "main"]);
    cas_6718_git(&project, &["checkout", "-qb", "repair/managed-files"]);
    rule.content = "Current authoritative source content".into();
    store.update(&rule).unwrap();
    syncer.sync_rule(&rule).unwrap();
    project
}

#[cfg(feature = "mcp-proxy")]
fn cas_8235_fixture() -> crate::test_env_guard::TestEnvGuard {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for name in std::env::vars_os()
        .map(|(name, _)| name)
        .collect::<Vec<_>>()
    {
        if name.to_string_lossy().starts_with("VIOLET_")
            || name.to_string_lossy().starts_with(
                cas_types::violet_compatibility::violet_compatibility()
                    .legacy_token_prefix
                    .as_str(),
            )
        {
            env.remove(name);
        }
    }
    let home = env.home().to_path_buf();
    env.set("XDG_CONFIG_HOME", home.join(".config"));
    env.set("CAS_CREDENTIALS_FILE", home.join("credentials.env"));
    env.set("CAS_SKIP_FACTORY_TOOLING", "1");
    env.set("SHELL", "/bin/bash");
    env.set("VIOLET_SLACK_TOKEN_SOUNDWAVE", "cas-8235-private-fixture");
    std::fs::write(
        home.join(".claude.json"),
        serde_json::json!({
            "mcpServers": {"violet": {
                "type": "http",
                "url": cas_types::violet_compatibility::violet_hub_url(),
                "headers": {"Authorization": "Bearer ${VIOLET_SLACK_TOKEN_SOUNDWAVE}"}
            }}
        })
        .to_string(),
    )
    .unwrap();
    env
}

// These subprocess tests re-run their original qualified names with --exact.

/// Reproduce a config whose metadata is readable but whose open stalls.
/// The parent owns the FIFO and kills the unfixed discovery subprocess.
#[cfg(unix)]
#[test]
fn discovery_skips_a_stalled_known_config_and_keeps_healthy_roots_cas_1514() {
    use crate::bounded_process::{Deadline, run_command};
    use crate::store::KnownRepoStore;
    use crate::bounded_process::Command;
    use std::time::{Duration, Instant};

    const CHILD: &str = "CAS_UPDATE_STALLED_CONFIG_FIXTURE";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = PathBuf::from(root);
        let healthy = root.join("healthy").canonicalize().unwrap();
        let blocked = root.join("blocked").canonicalize().unwrap();
        let copy = healthy.join(".cas/artifacts/cas-1514/copy");
        let started = Instant::now();
        let discovery = discover_local_projects(None);
        eprintln!("cas-1514 first discovery: {:?}", started.elapsed());
        assert!(started.elapsed() < Duration::from_secs(8));
        assert_eq!(discovery.projects, vec![healthy.clone()]);
        assert!(discovery.skipped_unregistered.iter().any(|skip| skip.project == blocked));
        assert!(discovery.skipped_unregistered.iter().any(|skip| skip.project == copy));

        // Successful observations cannot cache ownership settings across passes.
        std::fs::write(
            healthy.join(".cas/config.toml"),
            format!(
                "[project]\ncanonical_id = \"healthy\"\n[factory]\nartifacts_root = {:?}\n",
                root.to_string_lossy()
            ),
        )
        .unwrap();
        let started = Instant::now();
        let second = discover_local_projects(None);
        eprintln!("cas-1514 repeat discovery: {:?}", started.elapsed());
        assert!(started.elapsed() < Duration::from_secs(8));
        assert!(
            second.projects.is_empty(),
            "fresh exclusion: {:?}",
            second.projects
        );
        // Complete the native refresh path too: after excluding these roots
        // it must reach the host phase and write its normal JSON receipt.
        let mut args = update_test_args();
        args.all_projects = true;
        args.dry_run = true;
        args.refresh_receipt = Some(root.join("refresh.json"));
        let mut host_phase_ran = false;
        let started = Instant::now();
        refresh_all_projects_with_user_refresh(
            &args,
            &update_test_cli(true),
            None,
            None,
            None,
            None,
            || {
                host_phase_ran = true;
                ProjectPhase::Skipped("fixture host phase".into())
            },
        )
        .unwrap();
        eprintln!("cas-1514 native refresh: {:?}", started.elapsed());
        assert!(host_phase_ran);
        let receipt = read_refresh_receipt(args.refresh_receipt.as_ref().unwrap()).unwrap();
        assert_eq!(receipt["refresh_status"], "complete");
        assert!(receipt["projects"].as_array().unwrap().is_empty());
        assert!(
            receipt["skipped_unregistered"]
                .as_array()
                .unwrap()
                .iter()
                .any(|skip| skip["project"] == blocked.to_string_lossy().as_ref()
                    && skip["reason"].as_str().unwrap().contains("timed out"))
        );
        return;
    }

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    // A durable-looking fixture avoids the disposable-root ownership rule.
    let fixture = tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
    env.set_current_dir(env.home().to_path_buf());
    let healthy = fixture.path().join("healthy");
    let blocked = fixture.path().join("blocked");
    let copy = healthy.join(".cas/artifacts/cas-1514/copy");
    let store = crate::store::known_repos::open_host_known_repo_store().unwrap();
    for repo in [&healthy, &blocked, &copy] {
        make_project(repo);
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(repo)
                .status()
                .unwrap()
                .success()
        );
        store.upsert(repo).unwrap();
    }
    let fifo = blocked.join(".cas/config.toml");
    std::fs::remove_file(&fifo).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let output = run_command(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "cli::update::tests::discovery_skips_a_stalled_known_config_and_keeps_healthy_roots_cas_1514", "--nocapture"])
            .env(CHILD, fixture.path())
            .env("CAS_PROJECT_ROOTS", fixture.path()),
        Deadline::after(Duration::from_secs(20)), Duration::from_secs(20),
    ).expect("discovery must return despite a stalled known config");
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

#[cfg(unix)]
#[test]
fn skills_refresh_reports_git_index_lock_without_removing_it_cas_7c9b() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, SystemTime};

    let child_case = std::env::var("CAS7C9B_LOCK_CASE").ok();
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove("CAS_AGENT_ROLE");
    env.remove("CAS_SKIP_FACTORY_TOOLING");
    let probes = env.home().join("probes");
    std::fs::create_dir(&probes).unwrap();
    // Control only the external process-inspection boundary. Git and the
    // complete skills refresh remain real, including the actual lock error.
    for (case, seconds, ps, lsof, expected) in [
        ("recent", 10, "echo sh", "exit 1", "busy"),
        ("abandoned", 172800, "echo sh", "exit 1", "stale (no writer observed)"),
        ("held", 172800, "echo sh", "echo p42", "busy"),
        ("git_running", 172800, "echo git", "exit 1", "busy"),
        ("uncertain", 172800, "echo sh", "echo denied >&2; exit 1", "unknown ownership"),
    ] {
        if child_case.as_deref() != Some(case) {
            if child_case.is_some() {
                continue;
            }
            for (name, body) in [("ps", ps), ("lsof", lsof)] {
                let path = probes.join(name);
                std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let test = "cli::update::tests::skills_refresh_reports_git_index_lock_without_removing_it_cas_7c9b";
            let output = crate::bounded_process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test])
                .env("CAS7C9B_LOCK_CASE", case)
                .env("PATH", format!("{}:{}", probes.display(), std::env::var("PATH").unwrap()))
                .output()
                .unwrap();
            assert!(output.status.success(), "{case}: {}", String::from_utf8_lossy(&output.stderr));
            crate::test_child::assert_passed(&String::from_utf8_lossy(&output.stdout), test);
            continue;
        }
        let project = cas_6718_drifted_project(&env.home().join(case));
        let root = project.join(".cas");
        env.set("CAS_ROOT", &root);
        let index = std::fs::read(project.join(".git/index")).unwrap();
        let lock_path = project.join(".git/index.lock");
        let lock = std::fs::File::create(&lock_path).unwrap();
        lock.set_times(std::fs::FileTimes::new().set_modified(
            SystemTime::now() - Duration::from_secs(seconds),
        )).unwrap();
        drop(lock);
        let phase = refresh_project_files(&update_test_cli(true), &root, false);
        let ProjectPhase::Failed(finding) = phase else {
            panic!("{case}: locked skills refresh must fail: {phase:?}");
        };
        assert!(finding.contains(&format!("git index lock {expected}")), "{case}: {finding}");
        assert!(finding.contains(".git/index.lock") && finding.contains("age "), "{finding}");
        assert!(finding.contains("retry") && !finding.contains("Another git process"), "{finding}");
        assert_eq!(finding.contains("remove"), case == "abandoned", "{finding}");
        assert!(lock_path.exists(), "update must never remove the lock");
        assert_eq!(std::fs::read(project.join(".git/index")).unwrap(), index);
    }
}

// Keep the existing output assertions at their original source path.

#[cfg(unix)]
#[test]
fn cas_678d_round1_offline_violet_does_not_block_builtin_sync() {
    use std::os::unix::fs::symlink;
    struct NoNetwork;
    impl crate::cli::integrate::violet::HubProbe for NoNetwork {
        fn list_tools(&self, _: &cmcp_core::config::ServerConfig) -> crate::cli::integrate::violet::ProbeOutcome {
            panic!("no Violet configuration should require a network probe");
        }
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let home = env.home().to_path_buf();
    env.set("COLUMNS", "80");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    let account = home.join(".claude-operator@example.com");
    std::fs::create_dir_all(&account).unwrap();
    env.set("CLAUDE_CONFIG_DIR", &account);
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("outside-profile-with-a-very-long-name".repeat(3)).join("skills");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("operator.txt"), "preserve outside profile").unwrap();
    symlink(&target, account.join("skills")).unwrap();
    let cli = update_test_cli(true);
    let (result, output) = capture_phase(true, || sync_user_builtins_with_violet(&cli, || {
        crate::cli::integrate::violet_retirement::migrate_installed_hub_on_update_with_probe(&NoNetwork)
    }));
    result.unwrap();
    assert!(home.join(".claude/skills/cas-worker/SKILL.md").is_file());
    let warnings: Vec<_> = output.lines().filter(|line| !line.starts_with('{')).collect();
    assert!(warnings.iter().all(|line| line.chars().count() <= 78), "{output}");
    let normalized = warnings.join(" ");
    assert!(normalized.contains("outside HOME"), "{output}");
    assert!(output.contains("~/.claude-operator@example.com/skills"), "{output}");
    assert!(warnings.iter().all(|line| !line.contains(home.to_str().unwrap())), "{output}");
    let document: serde_json::Value = serde_json::from_str(output.lines().find(|line| line.starts_with('{')).unwrap()).unwrap();
    let full_warnings = document["warnings"].as_array().expect("JSON must preserve full warning paths");
    assert!(full_warnings.iter().any(|warning| warning.as_str().unwrap().contains(target.to_str().unwrap())), "{document}");
    assert!(warnings.iter().any(|line| line.contains("--verbose")), "{output}");
    assert!(!warnings.iter().any(|line| line.trim_start().starts_with("outside-profile-with")), "a path token was split: {output}");
    let mut verbose = update_test_cli(false);
    verbose.verbose = true;
    let (result, expanded) = capture_phase(true, || sync_user_builtins_with_violet(&verbose, || {
        crate::cli::integrate::violet_retirement::migrate_installed_hub_on_update_with_probe(&NoNetwork)
    }));
    result.unwrap();
    assert!(expanded.contains(target.to_str().unwrap()), "verbose must keep the full path token: {expanded}");
    assert!(warnings.iter().any(|line| line.trim() == "Retry: cas update --user"), "{output}");
    assert!(account.join("skills").is_symlink());
    // pin: migration must never alter the rejected external target's bytes.
    assert_eq!(std::fs::read_to_string(target.join("operator.txt")).unwrap(), "preserve outside profile");

    // The ordinary shared base is inside HOME and is already a trusted target.
    let shared = home.join(".cas/claude-base/skills");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::remove_file(account.join("skills")).unwrap();
    symlink(&shared, account.join("skills")).unwrap();
    let (result, accepted) = capture_phase(true, || sync_user_builtins_with_violet(&cli, || {
        crate::cli::integrate::violet_retirement::migrate_installed_hub_on_update_with_probe(&NoNetwork)
    }));
    result.unwrap();
    assert!(!accepted.contains("Violet migration skipped") && !accepted.contains("Violet update advisory"), "{accepted}");
    assert!(account.join("skills").is_symlink());
    assert!(shared.join("finish/SKILL.md").is_file());
}

#[test]
fn modified_reference_warning_wraps_losslessly_and_uses_user_scope_cas_5e59() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("NO_COLOR", "1");
    let home = env.home().to_path_buf();
    let root = crate::store::init_cas_dir(&home.join("project")).unwrap();
    env.set("CAS_ROOT", &root);
    let destination = home.join(".claude");
    std::fs::create_dir_all(&destination).unwrap();
    sync_all_builtins_for_harness(cas_mux::SupervisorCli::Claude, &destination).unwrap();
    let path = "skills/cas-worker/references/discipline.md";
    let edited = destination.join(path);
    let local = "# Local instructions\n\nPreserve every word of our local customization.\n";
    std::fs::write(&edited, local).unwrap();

    for columns in ["80", "120"] {
        env.set("COLUMNS", columns);
        let (result, output) = capture_phase(true, || {
            UpdateStepTracker::new(1, true).run("Distributing built-ins to user-level", || {
                sync_user_builtins_with_violet(&update_test_cli(false), || Ok(()))
            })
        });
        result.unwrap();
        let warning = output.split_once("[WARN]").expect("modified reference warning").1;
        assert!(output.lines().all(|line| ratatui::text::Line::from(line).width() <= 80), "{output}");
        let prose = warning.split_whitespace().collect::<Vec<_>>().join(" ");
        // pin: preserve the existing explanation in full; wrapping must not elide it.
        assert!(prose.contains("1 locally modified builtin reference file(s) in ~/.claude were preserved (content matches no version Cassy has shipped):"), "{output}");
        assert!(prose.contains(path), "{output}");
        // pin: lossless advice must keep every word and the actionable user command.
        assert!(prose.contains("Review each file; to accept the Cassy version, delete it and rerun `cas update --user`."), "{output}");
        assert!(output.lines().any(|line| line.contains("`cas update --user`.")), "{output}");
        assert!(!prose.contains("--sync") && !prose.contains('…'), "{output}");
        assert_eq!(std::fs::read_to_string(&edited).unwrap(), local);
    }

    // The same real reporting path must retain the project-scoped remedy.
    let result = SyncResult {
        modified_reference_files: vec![path.to_owned()],
        ..SyncResult::default()
    };
    let (reported, output) = capture_phase(true, || {
        report_builtin_sync(&result, ".claude", &ActiveTheme::default())
    });
    reported.unwrap();
    assert!(output.lines().all(|line| ratatui::text::Line::from(line).width() <= 80), "{output}");
    let prose = output.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(prose.contains("cas update --sync") && !prose.contains("--user"), "{output}");
}

#[test]
fn cloud_warning_summary_stays_under_the_non_ok_project_row() {
    let receipt = ProjectRefreshReceipt {
        project: PathBuf::from("/home/alice/projects/demo"),
        unregistered: false,
        retired_toml: None,
        migration: ProjectPhase::Ok("v248".to_owned()),
        search_index: ProjectPhase::Ok("up to date".to_owned()),
        skills: ProjectPhase::Ok("up to date".to_owned()),
        membership: ProjectPhase::Ok("up to date".to_owned()),
        cloud: ProjectPhase::Warning("4 queued".to_owned()),
        details: String::new(),
        documents: Vec::new(),
        timings: Default::default(),
        phase_details: vec![
            (true, String::new()),
            (true, String::new()),
            (true, String::new()),
            (true, String::new()),
            (false, "[WARN] Push incomplete · 4 pending\n".to_owned()),
        ],
    };
    let mut warnings = RepeatedWarningCollector::default();

    let detail = render_project_phase_details(&receipt, false, &mut warnings, "projects/demo");

    assert!(
        detail.contains("[WARN] Push incomplete · 4 pending"),
        "cloud warning summary missing from detail output: {detail:?}"
    );
}

#[test]
fn store_lock_failure_names_holders_and_the_remedy_cas_91a3() {
    let cas_root = Path::new("/projects/soundwave-config/.cas");
    let phase = ProjectPhase::Failed("migration: database error: database is locked".to_string());
    assert!(is_store_lock_error(phase.detail()));
    let holders = vec![
        crate::hub::HubLockHolder {
            pid: 4242,
            age: None,
            phase: None,
            command: Some("cas serve".to_string()),
        },
        crate::hub::HubLockHolder {
            pid: 4343,
            age: None,
            phase: None,
            command: None,
        },
    ];
    assert_eq!(
        store_lock_remedy(cas_root, &holders),
        "store held open by pid 4242 (cas serve), pid 4343; stop the Cassy sessions in /projects/soundwave-config and rerun `cas update`"
    );
    assert!(store_lock_remedy(cas_root, &[]).starts_with("another process holds its write lock"));
    // Any other failure keeps its own words.
    let other = name_store_lock_holders(
        ProjectPhase::Failed("migration: disk full".to_string()),
        cas_root,
    );
    assert_eq!(other.detail(), "migration: disk full");
}
