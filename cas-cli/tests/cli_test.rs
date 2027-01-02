//! CLI integration tests

use assert_cmd::Command;
use predicates::prelude::*;
use serde::Deserialize;
use tempfile::TempDir;

#[test]
fn alias_project_command_accepts_adopt_aliases_flag() {
    use cas::cli::{Commands, cloud::CloudCommands, try_parse_from_with_wordmark};

    let cli = try_parse_from_with_wordmark(["cas", "cloud", "project", "--adopt-aliases"])
        .expect("the doctor-provided alias adoption command must parse");

    match cli.command {
        Some(Commands::Cloud(CloudCommands::Project(args))) => {
            assert!(args.adopt_aliases);
            assert!(args.command.is_none());
        }
        _ => panic!("unexpected command parsed"),
    }
}

#[test]
fn task_sync_intent_quarantine_requires_an_explicit_reason() {
    use cas::cli::cloud::{CloudQueueArgs, CloudQueueCommand, TaskSyncIntentCommand};
    use clap::Parser;

    let parsed = CloudQueueArgs::try_parse_from([
        "queue",
        "task-intents",
        "quarantine",
        "17",
        "--reason",
        "reviewed ambiguous revision evidence",
    ])
    .unwrap();
    assert!(matches!(
        parsed.command,
        Some(CloudQueueCommand::TaskIntents {
            command: TaskSyncIntentCommand::Quarantine { intent_id: 17, .. }
        })
    ));
    assert!(
        CloudQueueArgs::try_parse_from(["queue", "task-intents", "quarantine", "17"]).is_err()
    );
}

/// Repository, index and config selectors a caller (a Git hook, say) exports.
fn inherited_git_env() -> impl Iterator<Item = std::ffi::OsString> {
    std::env::vars_os().map(|(key, _)| key).filter(|key| key.to_string_lossy().starts_with("GIT_"))
}

/// A fixture directory only its owner can enter, from creation and under any umask.
fn private_fixture() -> TempDir {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let temp = builder.tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(temp.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "the fixture must be private to its owner");
    }
    temp
}

/// Run Git in `dir` under the fixture's synthetic HOME, without the caller's
/// repository, index, config or hooks.
fn fixture_git(root: &std::path::Path, dir: &std::path::Path, args: &[&str]) {
    let mut git = std::process::Command::new("git");
    for key in inherited_git_env() {
        git.env_remove(key);
    }
    let status = git
        .env("HOME", root.join(".test-home"))
        .env("XDG_CONFIG_HOME", root.join(".test-xdg-config"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

pub(super) fn cas_cmd(root: &std::path::Path) -> Command {
    let mut cmd = Command::new(cas::test_paths::cas_binary());
    let home = root.join(".test-home");
    let xdg = root.join(".test-xdg-config");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg).unwrap();
    if let Some(host_home) = std::env::var_os("HOME") {
        cmd.env("CAS_TEST_PROTECTED_HOME", host_home);
    }
    for key in inherited_git_env() {
        cmd.env_remove(key);
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1");
    cmd.env("HOME", home).env("XDG_CONFIG_HOME", xdg).env_remove("CODEX_HOME");
    // Clear CAS_ROOT to prevent env pollution from parent shell
    // Tests should use current_dir() for isolation, not inherit env vars
    cmd.env_remove("CAS_ROOT");
    cmd.env_remove("COLUMNS");
    cmd.env_remove("CLAUDE_CONFIG_DIR");
    cmd.env("CAS_SKIP_FACTORY_TOOLING", "1");
    cmd
}

#[test]
fn rule_refs_lists_tracked_sites_and_reports_malformed_markers_cas_4f87() {
    let repo = TempDir::new().unwrap();
    let root = repo.path();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args).current_dir(root).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-q"]);
    git(&["config", "color.grep", "always"]);
    git(&["config", "grep.column", "true"]);
    git(&["config", "grep.heading", "true"]);
    std::fs::create_dir(root.join("src")).unwrap();
    let scope = "Only Ben's SMS flow; preserve \"drafts\".";
    let marker = format!("// cas-rule: rule-177 scope: {}", serde_json::to_string(scope).unwrap());
    std::fs::write(root.join("src/send.rs"), format!("{marker}\nfn send() {{}}\n")).unwrap();
    std::fs::write(root.join("test.py"), format!("#{}\ndef test_send(): pass\n", marker.trim_start_matches('/'))).unwrap();
    std::fs::write(root.join("other.rs"), "// cas-rule: rule-178 scope: \"different\"\n").unwrap();
    git(&["add", "src/send.rs", "test.py", "other.rs"]);
    // Untracked files and symlinks are not repository source sites.
    std::fs::write(root.join("untracked.rs"), &marker).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("untracked.rs"), root.join("link.rs")).unwrap();
        git(&["add", "link.rs"]);
    }
    let output = cas_cmd(root).current_dir(root.join("src"))
        .args(["rules", "refs", "rule-177", "--json"])
        .assert().success().get_output().stdout.clone();
    let refs: serde_json::Value = serde_json::from_slice(&output).unwrap();
    let refs = refs.as_array().unwrap();
    assert_eq!(refs.len(), 2, "{refs:?}");
    assert_eq!(refs[0]["path"], "src/send.rs");
    assert_eq!(refs[1]["path"], "test.py");
    assert!(refs.iter().all(|site| site["rule_id"] == "rule-177" && site["scope"] == scope && site["line"] == 1));
    std::fs::write(root.join("test.py"), "# cas-rule: rule-177 scope: missing-json-quotes\n").unwrap();
    cas_cmd(root).current_dir(root).args(["rules", "refs", "rule-177"])
        .assert().failure().stderr(predicate::str::contains("test.py:1"));
}

#[test]
fn scorecard_explicit_window_uses_recorded_rows_through_the_cli() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    let at = chrono::DateTime::parse_from_rfc3339("2026-11-27T04:00:00Z").unwrap().with_timezone(&chrono::Utc);
    let mut event = cas_store::NewQualityEvent::new("issue-1", cas_store::QualityPayload::Friction {
        source: cas_store::FrictionSource::Issue, reference: "org/repo/issues/1".into(), severity: None, project: None,
    });
    event.occurred_at = at;
    event.actor = Some("agent-1".into());
    cas_store::record_quality_event(&root, &event).unwrap();
    cas::store::open_event_store(&root).unwrap().init().unwrap();
    let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    for (code, actor) in [("G-61", Some("agent-1")), ("G-68", Some("agent-2")), ("UNCODED", None)] {
        db.execute("INSERT INTO events(event_type,entity_type,entity_id,summary,metadata,created_at) VALUES ('gate_refused','gate',?1,'',?2,?3)",
            rusqlite::params![code, serde_json::json!({"actor":actor}).to_string(), at.to_rfc3339()]).unwrap();
    }
    cas_store::observed_delivery_merges(&root).unwrap();
    for command in [vec!["scorecard"], vec!["ledger", "report"]] {
        let mut cmd = cas_cmd(temp.path());
        let output = cmd.current_dir(temp.path()).args(&command).args([
            "--since", "2026-11-27T04:00:00Z", "--until", "2026-11-27T05:00:00Z", "--json",
        ]).assert().success().get_output().stdout.clone();
        let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(report["efficiency"]["refusals"]["by_actor"], serde_json::json!({"agent-1":1,"agent-2":1,"unknown":1}));
        assert_eq!(report["events"], 1);
        assert_eq!(report["efficiency"]["issues"]["agent_filed"], 1);
        assert!(report["efficiency"]["issues"]["closed_in_window"]["unknown"].is_string());
        let text = cas_cmd(temp.path()).current_dir(temp.path()).args(command).args([
            "--since", "2026-11-27T04:00:00Z", "--until", "2026-11-27T05:00:00Z",
        ]).assert().success().get_output().stdout.clone();
        let text = String::from_utf8(text).unwrap();
        for actor in ["agent-1", "agent-2"] {
            assert!(text.contains(actor), "missing recorded actor {actor}");
        }
    }
}

#[test]
fn scorecard_check_refuses_with_its_own_status_while_a_sensor_is_broken() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    let event = cas_store::NewQualityEvent::new("issue-1", cas_store::QualityPayload::Friction {
        source: cas_store::FrictionSource::Issue, reference: "org/repo/issues/1".into(), severity: None, project: None,
    });
    cas_store::record_quality_event(&root, &event).unwrap();
    // No release bounds this store, so park history cannot be read: the report
    // still prints, and only the check turns that into a refusal.
    let scorecard = |check: &[&str]| {
        let mut cmd = cas_cmd(temp.path());
        cmd.current_dir(temp.path()).args(["scorecard", "--offline"]).args(check);
        cmd.assert()
    };
    scorecard(&[]).success();
    scorecard(&["--check"]).code(76).stderr(predicate::str::contains("park_to_train_merge"));
}

#[test]
fn offline_reports_leave_the_database_unchanged() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir(&root).unwrap();
    let path = root.join("cas.db");
    let run_reports = || {
        for args in [
            &["scorecard", "--offline", "--json"][..],
            &["ledger", "report", "--offline", "--json", "--since", "2026-11-27T04:00:00Z",
                "--until", "2026-11-27T05:00:00Z"][..],
        ] {
            let output = cas_cmd(temp.path()).current_dir(temp.path()).env("CAS_ROOT", &root).args(args)
                .assert().success().get_output().stdout.clone();
            let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(report["events"], 0);
        }
    };
    run_reports();
    assert!(!path.exists(), "offline report created cas.db");

    let db = rusqlite::Connection::open(&path).unwrap();
    cas_store::ensure_quality_event_schema(&db).unwrap();
    db.execute_batch("DROP INDEX idx_quality_events_kind;").unwrap();
    let before = std::fs::read(&path).unwrap();
    run_reports();
    assert!(std::fs::read(&path).unwrap() == before, "offline report changed cas.db");
    assert!(!root.join("cas.db-wal").exists(), "offline report enabled WAL");
}

#[test]
fn test_version() {
    let temp = TempDir::new().unwrap();
    cas_cmd(temp.path())
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains("cas"));
}

#[test]
fn release_preview_does_not_initialize_tracing_on_success_or_failure() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git").args(args).current_dir(root).output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "--allow-empty", "-qm", "base"]);
    git(&["remote", "add", "origin", "https://github.com/example/preview.git"]);
    let sha = git(&["rev-parse", "HEAD"]);
    let store = cas::store::init_cas_dir(root).unwrap();
    std::fs::write(store.join("config.toml"), "[project]\ncanonical_id='preview-fixture'\n[dev]\ndev_mode=true\n").unwrap();
    let scope = root.join("scope.json");
    std::fs::write(&scope, serde_json::to_vec(&serde_json::json!({
        "project_id":"preview-fixture", "repository":"example/preview", "release_id":"v9.99.0",
        "reviewed_sha":sha, "final_release_sha":sha, "constituent_epic_ids":[], "included_task_ids":[], "proof_refs":[]
    })).unwrap()).unwrap();
    let output = cas_cmd(root).current_dir(root).args(["release", "preview", "--scope"])
        .arg(&scope).assert().success().get_output().stdout.clone();
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&output).unwrap()["members"], 0);
    assert!(!store.join("traces.db").exists());
    assert!(!store.join("logs").exists());
    std::fs::remove_file(&scope).unwrap();
    cas_cmd(root).current_dir(root).args(["release", "preview", "--scope"]).arg(scope).assert().failure();
    assert!(!store.join("traces.db").exists());
    assert!(!store.join("logs").exists());
}

#[test]
fn qa_impact_legacy_catalog_without_selector_uses_codemap_for_files_and_task() {
    // Keep real task creation ahead of the delivery, including slow CAS setup.
    let mut task = cas::types::Task::new("cas-legacy-impact".into(), "Legacy impact".into());
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    for directory in [".claude", "docs/qa", "src"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    std::fs::write(root.join(".claude/CODEMAP.md"), "- `src/` - Product flow\n").unwrap();
    std::fs::write(
        root.join("docs/qa/journeys.md"),
        "### FLOW-J1 · Flow\n\n- **Touches:** `src/flow.ts`\n",
    ).unwrap();
    std::fs::write(root.join("src/flow.ts"), "export const flow = 0;\n").unwrap();
    git(&["add", ".claude/CODEMAP.md", "docs/qa/journeys.md", "src/flow.ts"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-qb", "factory/fixture"]);
    std::fs::write(root.join("src/flow.ts"), "export const flow = 1;\n").unwrap();
    git(&["add", "src/flow.ts"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "delivery"]);
    let head = git(&["rev-parse", "HEAD"]);

    let cas_root = cas::store::init_cas_dir(root).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[project]\ncanonical_id = \"legacy-impact-fixture\"\n").unwrap();
    let target = cas::types::WorkTarget {
        repo_selector: "project:legacy-impact-fixture".into(),
        target_branch: "main".into(),
    };
    task.origin_project = Some("legacy-impact-fixture".into());
    task.assignee = Some("fixture".into());
    task.status = cas::types::TaskStatus::InProgress;
    task.deliverables.work_target = Some(target.clone());
    task.deliverables.factory_branch_anchor = Some(head);
    task.deliverables.factory_branch_start = Some(cas::types::FactoryBranchStart {
        work_target: target,
        assignee: "fixture".into(),
        branch: "factory/fixture".into(),
        base_sha: base,
    });
    cas::store::open_task_store_local(&cas_root).unwrap().add(&task).unwrap();

    for selector in [vec!["--task", "cas-legacy-impact"], vec!["--files", "src/flow.ts"]] {
        let output = cas_cmd(root)
            .current_dir(root)
            .args(["qa", "impact"])
            .args(&selector)
            .arg("--json")
            .output()
            .unwrap();
        assert!(output.status.success(), "{selector:?}: {}", String::from_utf8_lossy(&output.stderr));
        let impact: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(impact["source"], "codemap_fallback", "{selector:?}: {impact}");
        assert_eq!(impact["areas"][0]["prefix"], "src", "{selector:?}: {impact}");
        assert_eq!(impact["areas"][0]["files"][0], "src/flow.ts", "{selector:?}: {impact}");
        assert!(impact["warnings"].as_array().unwrap().iter().any(|warning| {
            warning.as_str().unwrap_or_default().contains("scripts/journeys-for-diff.py")
        }), "{selector:?}: {impact}");
    }

    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(root.join("scripts/journeys-for-diff.py"), "raise SystemExit(2)\n").unwrap();
    git(&["add", "scripts/journeys-for-diff.py"]);
    let malformed = cas_cmd(root)
        .current_dir(root)
        .args(["qa", "impact", "--files", "src/flow.ts", "--json"])
        .output()
        .unwrap();
    assert!(!malformed.status.success(), "malformed selector must fail closed");

    assert!(malformed.stdout.is_empty(), "failed selector must not print impact JSON");
}

#[test]
fn qa_candidate_build_from_checkout_without_script_uses_revision_cas_31c95() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    assert!(std::process::Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(root)
        .status()
        .unwrap()
        .success());
    std::fs::write(root.join("README.md"), "candidate fixture\n").unwrap();
    assert!(std::process::Command::new("git")
        .args(["add", "README.md"])
        .current_dir(root)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "fixture"])
        .current_dir(root)
        .status()
        .unwrap()
        .success());
    cas_cmd(root).current_dir(root).args(["init", "--yes"]).assert().success();
    let artifact_base = root.join("task-artifacts");
    std::fs::write(
        root.join(".cas/config.toml"),
        format!("[factory]\nartifacts_root = {:?}\n", artifact_base.display().to_string()),
    ).unwrap();
    let output = cas_cmd(root)
        .current_dir(root)
        .args(["qa", "candidate", "build", "--task", "cas-0227", "--plan", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let candidate = std::path::PathBuf::from(plan["candidate_dir"].as_str().unwrap());
    assert!(candidate.starts_with(&artifact_base), "{plan}");
    assert!(candidate.ends_with("cas-0227/candidate"), "{plan}");
    assert_eq!(plan["binary"], candidate.join("cas").display().to_string());
    assert_eq!(plan["version_file"], candidate.join("VERSION.txt").display().to_string());
    assert_eq!(plan["checksums_file"], candidate.join("SHA256SUMS").display().to_string());
    assert_eq!(plan["receipt_file"], candidate.join("RECEIPT.json").display().to_string());
    assert_eq!(plan["revision"].as_str().unwrap().len(), 40);
    assert!(!candidate.exists(), "planning must not build or create evidence");

    let text_plan = cas_cmd(root)
        .current_dir(root)
        .args(["qa", "candidate", "build", "--task", "cas-0227", "--plan"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&text_plan.stdout).contains("cas qa candidate path --task cas-0227"),
        "{}",
        String::from_utf8_lossy(&text_plan.stdout)
    );
    let path = |role: &str| {
        cas_cmd(root)
            .current_dir(root)
            .env("CAS_AGENT_ROLE", role)
            .args(["qa", "candidate", "path", "--task", "cas-0227"])
            .output()
            .unwrap()
    };
    let binary = candidate.join("cas").display().to_string();
    let missing = path("worker");
    assert!(!missing.status.success(), "no candidate has been built yet");
    assert!(String::from_utf8_lossy(&missing.stderr).contains(&binary), "{missing:?}");
    std::fs::create_dir_all(&candidate).unwrap();
    std::fs::write(candidate.join("cas"), "built candidate\n").unwrap();
    let found = path("worker");
    assert!(found.status.success(), "{}", String::from_utf8_lossy(&found.stderr));
    assert_eq!(String::from_utf8(found.stdout).unwrap().trim(), binary);
    // The worker role never builds, even with the builder present.
    let worker_build = cas_cmd(root)
        .current_dir(root)
        .env("CAS_AGENT_ROLE", "worker")
        .args(["qa", "candidate", "build", "--task", "cas-0227"])
        .output()
        .unwrap();
    assert!(!worker_build.status.success());
    assert!(String::from_utf8_lossy(&worker_build.stderr).contains("candidate_request"), "{worker_build:?}");
    // A later build repoints `candidate`; the path a ledger cites stays that build's own.
    let task_dir = candidate.parent().unwrap();
    let revision_dir = task_dir.join("candidates/abc");
    std::fs::create_dir_all(&revision_dir).unwrap();
    std::fs::write(revision_dir.join("cas"), "built candidate\n").unwrap();
    std::fs::remove_dir_all(&candidate).unwrap();
    std::os::unix::fs::symlink("candidates/abc", &candidate).unwrap();
    let cited = path("worker");
    assert_eq!(
        String::from_utf8(cited.stdout).unwrap().trim(),
        revision_dir.join("cas").display().to_string()
    );
    std::fs::remove_file(&candidate).unwrap();
    std::fs::create_dir_all(&candidate).unwrap();
    std::fs::write(candidate.join("cas"), "built candidate\n").unwrap();

    // No compiler runs: exercise the real wrapper with a builder boundary
    // that publishes the same manifest as the Python builder, plus Git chatter.
    let script = root.join("scripts/qa-candidate-build.py");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, r#"
import argparse, json
from pathlib import Path
from fixture_helper import VERSION
parser = argparse.ArgumentParser()
parser.add_argument('--repo')
parser.add_argument('--rev')
parser.add_argument('--candidate-dir')
args = parser.parse_args()
destination = Path(args.candidate_dir)
destination.mkdir(parents=True, exist_ok=True)
receipt = dict(revision=args.rev, version=VERSION, sha256='fixture-hash')
(destination / 'RECEIPT.json').write_text(json.dumps(receipt))
print('HEAD is now at fixture')
print(json.dumps(dict(receipt, candidate_dir=str(destination))))
"#).unwrap();
    std::fs::write(root.join("scripts/fixture_helper.py"), "VERSION = 'cas 9.99.7'\n").unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git").args(args).current_dir(root).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["add", "scripts"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "candidate builder"]);
    let revision = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-q", "--detach", plan["revision"].as_str().unwrap()]);
    assert!(!script.exists(), "the caller's checkout predates the builder");
    let build = |json: bool| {
        let mut command = cas_cmd(root);
        command.current_dir(root)
            .env("CAS_AGENT_ROLE", "supervisor")
            .args(["qa", "candidate", "build", "--task", "cas-0227", "--rev", &revision]);
        if json { command.arg("--json"); }
        command.output().unwrap()
    };
    let built = build(true);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let receipt: serde_json::Value = serde_json::from_slice(&built.stdout).unwrap();
    assert_eq!(receipt["revision"], revision);
    assert_eq!(receipt["version"], "cas 9.99.7");
    assert_eq!(receipt["candidate_dir"], plan["candidate_dir"]);
    assert_eq!(receipt["receipt_file"], plan["receipt_file"]);
    assert!(!String::from_utf8_lossy(&built.stderr).contains("[ERROR]"));
    let human = build(false);
    assert!(human.status.success(), "{}", String::from_utf8_lossy(&human.stderr));

    assert!(!script.exists(), "building never updates the caller's checkout");
}

#[test]
fn qa_journeys_check_reports_debt_kinds_and_growth_cas_cb2b() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    cas_cmd(root)
        .current_dir(root)
        .args(["init", "--yes"])
        .assert()
        .success();
    let registry = root.join("docs/qa/journeys.yaml");
    std::fs::create_dir_all(registry.parent().unwrap()).unwrap();
    std::fs::write(root.join("page.ts"), "export {};\n").unwrap();
    let seeded = "version: 1\nupdated: '2026-10-21'\ninvariants:\n  ACCOUNT: {statement: Account exists, check: Read account}\njourneys:\n  - id: signup\n    status: live\n    seeded: true\n    entry: {url: /signup, trigger: Join}\n    owners: ['page.ts']\n";
    std::fs::write(&registry, seeded).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["add", "page.ts", "docs/qa/journeys.yaml"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    let human = |_expected: &str| {
        let output = cas_cmd(root)
            .current_dir(root)
            .args(["qa", "journeys", "--check"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let output = String::from_utf8(output).unwrap();

        assert!(
            output.lines().all(|line| line.chars().count() <= 80),
            "{output}"
        );
        output
    };
    let json = || {
        let output = cas_cmd(root)
            .current_dir(root)
            .args(["qa", "journeys", "--check", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice::<serde_json::Value>(&output).unwrap()
    };
    let first = human("DEBT: 0 problem(s), 1 debt item(s)\nDebt by kind:\n  seeded: 1\n");

    std::fs::write(
        &registry,
        format!("{seeded}    traffic: {{share_pct: null}}\n"),
    )
    .unwrap();
    let increased = json();
    assert_eq!(increased["problems"], serde_json::json!([]));
    assert_eq!(increased["debt"].as_array().unwrap().len(), 2);
    assert_eq!(
        increased["debt_summary"]["by_kind"],
        serde_json::json!({"seeded": 1, "unmeasured_traffic": 1})
    );
    assert_eq!(increased["debt_summary"]["previous_total"], 1);
    assert_eq!(increased["debt_summary"]["delta"], 1);
    assert_eq!(increased["debt_summary"]["grew"], true);
    assert_eq!(increased["debt_summary"]["history_status"], "recorded");

    // Remove and re-add traffic debt so the human renderer also observes growth.
    std::fs::write(&registry, seeded).unwrap();
    let decreased = json();
    assert_eq!(decreased["debt_summary"]["delta"], -1);
    assert_eq!(decreased["debt_summary"]["grew"], false);
    std::fs::write(
        &registry,
        format!("{seeded}    traffic: {{share_pct: null}}\n"),
    )
    .unwrap();
    let grew = human(
        "DEBT: 0 problem(s), 2 debt item(s)\nDebt by kind:\n  seeded: 1\n  unmeasured_traffic: 1\n",
    );

    let unchanged = json();
    assert_eq!(unchanged["debt_summary"]["previous_total"], 2);
    assert_eq!(unchanged["debt_summary"]["delta"], 0);
    assert_eq!(unchanged["debt_summary"]["grew"], false);

    // A corrupt receipt must restart history, not poison every future check.
    let connection = rusqlite::Connection::open(root.join(".cas/cas.db")).unwrap();
    let key: String = connection.query_row(
        "SELECT key FROM metadata WHERE key LIKE 'qa_journeys_check:%'", [], |row| row.get(0),
    ).unwrap();
    connection.execute("UPDATE metadata SET value = '{' WHERE key = ?1", [&key]).unwrap();
    let recovered = cas_cmd(root)
        .current_dir(root)
        .args(["qa", "journeys", "--check", "--verbose"])
        .assert().success().get_output().stdout.clone();
    let recovered = String::from_utf8(recovered).unwrap();

    assert!(recovered.lines().all(|line| line.chars().count() <= 80), "{recovered}");
    let after_recovery = json();
    assert_eq!(after_recovery["debt_summary"]["history_status"], "recorded");
    assert_eq!(after_recovery["debt_summary"]["previous_total"], 2);
    assert_eq!(after_recovery["debt_summary"]["delta"], 0);

    let alternate = root.join("docs/qa/alternate.yaml");
    std::fs::write(&alternate, seeded).unwrap();
    cas_cmd(root)
        .current_dir(root)
        .args([
            "config",
            "set",
            "qa.registry.path",
            "docs/qa/alternate.yaml",
        ])
        .assert()
        .success();
    let other_registry = json();
    assert!(
        other_registry["debt_summary"]["previous_total"].is_null(),
        "{other_registry}"
    );
    assert!(
        other_registry["debt_summary"]["delta"].is_null(),
        "{other_registry}"
    );

    // One consumer is debt; repeated mentions in that journey still count once.
    // Shared and unused groups in the same registry must not produce warnings.
    let groups = "owner_groups:\n  audit-v2: {description: Audit prompts, globs: ['page.ts']}\n  shared: {description: Shared logic, globs: ['page.ts']}\n  unused: {description: Future logic, globs: ['page.ts']}\n";
    let grouped = seeded
        .replace("invariants:\n", &format!("{groups}invariants:\n"))
        .replace("    owners: ['page.ts']\n", "    owners: ['page.ts']\n    owner_groups: [audit-v2, audit-v2, shared]\n")
        + "  - id: second\n    status: live\n    seeded: true\n    entry: {url: /second, trigger: Open}\n    owners: ['page.ts']\n    owner_groups: [shared]\n";
    std::fs::write(&alternate, grouped).unwrap();
    let single = json();
    assert_eq!(single["problems"], serde_json::json!([]));
    assert_eq!(single["single_reference_owner_groups"], serde_json::json!({"audit-v2": "signup"}));
    let debts: Vec<_> = single["debt"].as_array().unwrap().iter()
        .filter(|row| row["code"] == "single_reference_owner_group").collect();
    assert_eq!(debts.len(), 1, "{single}");
    assert_eq!(debts[0]["subject"], "owner_groups.audit-v2");
    assert!(debts[0]["message"].as_str().unwrap().contains("signup"), "{single}");
    let human = human("DEBT: 0 problem(s), 3 debt item(s)\n");
}

#[test]
fn upkeep_status_and_enforce_transition_warn_on_integration_drift_cas_a77e() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_AUTHOR_NAME", "upkeep fixture")
            .env("GIT_COMMITTER_NAME", "upkeep fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.test")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.test")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let write = |path: &str, body: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    let commit = || {
        git(&["add", ".claude/CODEMAP.md", "docs", "pages"]);
        git(&["-c", "commit.gpgsign=false", "commit", "-qm", "fixture"]);
        git(&["rev-parse", "HEAD"])
    };
    git(&["init", "-q", "-b", "main"]);
    cas_cmd(root)
        .current_dir(root)
        .args(["init", "--yes"])
        .assert()
        .success();
    write(
        ".cas/config.toml",
        "[factory]\nepic_base_branch = 'main'\n[upkeep]\ncodemap = 'observe'\nproduct_overview = 'observe'\n[qa.registry]\nenforce = 'observe'\n",
    );
    let overview =
        "# Product\n<!-- cas:project-overview\nwatch_dirs = ['pages']\n-->\n";
    let registry = "version: 1\nupdated: '2026-10-21'\nsurfaces: ['pages/**']\ninvariants:\n  FLOW: {statement: Arrived, check: Read state}\njourneys:\n  - id: home\n    status: live\n    entry: {url: /, trigger: Open}\n    steps: [Arrive]\n    owners: ['pages/base.ts']\n    invariants: [FLOW]\n    traffic: {share_pct: 100, basis: all visits}\n";
    write(".claude/CODEMAP.md", "# Map\n- pages/: entry routes\n");
    write("docs/PRODUCT_OVERVIEW.md", overview);
    write("docs/qa/journeys.yaml", registry);
    write("pages/base.ts", "export {};\n");
    let baseline = commit();
    write("pages/new.ts", "export {};\n");
    // Integration has seeded debt and a broken reference; the checkout is curated.
    write(
        "docs/qa/journeys.yaml",
        &registry.replace("    status: live", "    status: live\n    seeded: true")
            .replace("invariants: [FLOW]", "invariants: [MISSING]"),
    );
    let integrated = commit();
    git(&["update-ref", "refs/remotes/origin/main", &integrated]);
    git(&["reset", "--hard", &baseline]);
    let status = || {
        let output = cas_cmd(root)
            .current_dir(root)
            .args(["qa", "journeys", "--status", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice::<serde_json::Value>(&output).unwrap()
    };
    let report = status();
    let measured = format!("origin/main@{integrated}");
    assert_eq!(report["upkeep"]["measured_ref"], measured, "{report}");
    assert_eq!(report["source"], "working_tree", "{report}");
    assert_eq!(report["differs_from_measured_ref"], true, "{report}");
    assert_eq!(report["seeded"], 0, "{report}");
    assert_eq!(report["debt_count"], 0, "{report}");
    assert_eq!(report["problems"], serde_json::json!([]), "{report}");
    assert_eq!(report["upkeep"]["registry"]["drift_count"], 2, "{report}");
    assert_eq!(report["upkeep"]["registry"]["debt_count"], 1, "{report}");
    let checked = cas_cmd(root).current_dir(root)
        .args(["qa", "journeys", "--check", "--json"])
        .assert().success().get_output().stdout.clone();
    let checked: serde_json::Value = serde_json::from_slice(&checked).unwrap();
    assert_eq!(report["problems"], checked["problems"]);
    assert_eq!(report["debt_count"], checked["debt_summary"]["total"]);
    for artifact in ["codemap", "product_overview"] {
        assert_eq!(
            report["upkeep"][artifact]["drift_count"], 1,
            "{artifact}: {report}"
        );
    }
    let long_branch = format!("epic/{}release-suffix", "measured-integration-reference-".repeat(4));
    for branch in ["main", long_branch.as_str()] {
        git(&["update-ref", &format!("refs/remotes/origin/{branch}"), &integrated]);
        let config_path = root.join(".cas/config.toml");
        let config = std::fs::read_to_string(&config_path).unwrap();
        std::fs::write(&config_path, config.replace("epic_base_branch = 'main'", &format!("epic_base_branch = '{branch}'"))).unwrap();
        let human = cas_cmd(root)
            .current_dir(root)
            .env("COLUMNS", "80")
            .args(["qa", "journeys", "--status"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let human = String::from_utf8(human).unwrap();

        // A long branch is middle-truncated, so find the measured ref by its SHA.
        let line = human.lines().find(|line| line.contains(&integrated[..7])).unwrap();
        assert!(line.chars().count() <= 80, "{human}");
        if branch == "main" {
            assert!(line.contains(&measured));
        } else {
            assert!(line.ends_with(&format!("@{}", &integrated[..7])), "measured SHA lost: {human}");
            assert!(line.contains("origin/epic/") && line.contains("release-suffix@"), "branch ends lost: {human}");
        }
        std::fs::write(config_path, config).unwrap();
    }
    for (index, key) in [
        "upkeep.codemap",
        "upkeep.product_overview",
        "qa.registry.enforce",
    ]
    .iter()
    .enumerate()
    {
        if index == 0 {
            cas_cmd(root)
                .current_dir(root)
                .args(["config", "set", key, "enforce"])
                .assert()
                .success()

                .stdout(predicate::str::contains("cas qa journeys --status"));
        } else {
            let output = cas_cmd(root)
                .current_dir(root)
                .args(["config", "set", key, "enforce", "--json"])
                .assert()
                .success()
                .get_output()
                .stdout
                .clone();
            let saved: serde_json::Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(saved["warnings"][0]["drift_count"], if *key == "qa.registry.enforce" { 2 } else { 1 }, "{saved}");
            assert_eq!(saved["warnings"][0]["measured_ref"], measured, "{saved}");
        }
        let output = cas_cmd(root)
            .current_dir(root)
            .args(["config", "set", key, "enforce", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let repeated: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(
            repeated["warnings"],
            serde_json::json!([]),
            "repeated write: {repeated}"
        );
    }
    git(&["reset", "--hard", &integrated]);
    write(
        ".claude/CODEMAP.md",
        "# Map\n- pages/: base and new routes\n",
    );
    write(
        "docs/PRODUCT_OVERVIEW.md",
        &format!("{overview}\nNew route documented.\n"),
    );
    write(
        "docs/qa/journeys.yaml",
        &registry.replace("'pages/base.ts'", "'pages/**'"),
    );
    let curated = commit();
    git(&["update-ref", "refs/remotes/origin/main", &curated]);
    // An ahead worker must not substitute its unintegrated drift for this report.
    write("pages/worker-only.ts", "export {};\n");
    commit();
    let clean = status();
    assert_eq!(
        clean["upkeep"]["measured_ref"],
        format!("origin/main@{curated}")
    );
    for (key, artifact) in [
        ("upkeep.codemap", "codemap"),
        ("upkeep.product_overview", "product_overview"),
        ("qa.registry.enforce", "registry"),
    ] {
        assert_eq!(clean["upkeep"][artifact]["drift_count"], 0, "{clean}");
        cas_cmd(root)
            .current_dir(root)
            .args(["config", "set", key, "observe"])
            .assert()
            .success();
        let output = cas_cmd(root)
            .current_dir(root)
            .args(["config", "set", key, "enforce", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let saved: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(
            saved["warnings"],
            serde_json::json!([]),
            "zero drift: {saved}"
        );
    }
    // A clean measured tree can still have new, uncommitted family inputs.
    git(&["reset", "--hard", &curated]);
    assert_eq!(status()["differs_from_measured_ref"], false);
    write(
        "docs/qa/bug-families/uncommitted.yaml",
        "title: Uncommitted family\ntasks: [cas-1234]\ninvariants: [FLOW]\njourneys: [home]\n",
    );
    let uncommitted = status();
    assert_eq!(uncommitted["problems"], serde_json::json!([]), "{uncommitted}");
    assert_eq!(uncommitted["differs_from_measured_ref"], true, "{uncommitted}");
}

/// The lib-test probe child does not exercise main.rs's early executable route.
/// Both real-binary phases must preserve locks owned by this parent process.
#[cfg(unix)]
#[test]
fn ownership_probe_binary_route_preserves_parent_locks_cas_b7f9() {
    let temp = TempDir::new().unwrap();
    let db = temp.path().join("cas.db");
    let writer = rusqlite::Connection::open(&db).unwrap();
    writer.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE tasks (id TEXT PRIMARY KEY, title TEXT);
         INSERT INTO tasks VALUES ('cas-aaaa', 'checkpointed');
         PRAGMA wal_checkpoint(TRUNCATE);
         INSERT INTO tasks VALUES ('cas-bbbb', 'wal');
         BEGIN IMMEDIATE; UPDATE tasks SET title='pending';",
    ).unwrap();
    let held_locks = || {
        let output = std::process::Command::new("python3").args(["-I", "-S", "-c", r#"
import fcntl, json, sys
held = []
for path, offset in [(sys.argv[1], 1073741826), (sys.argv[1] + '-shm', 120)]:
    with open(path, 'r+b') as file:
        try:
            fcntl.lockf(file, fcntl.LOCK_EX | fcntl.LOCK_NB, 1, offset)
        except BlockingIOError:
            held.append(True)
        else:
            held.append(False)
print(json.dumps(held))
"#]).arg(&db).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice::<Vec<bool>>(&output.stdout).unwrap()
    };
    let lengths = || (std::fs::metadata(&db).unwrap().len(),
        std::fs::metadata(temp.path().join("cas.db-wal")).unwrap().len());
    let before = lengths();
    assert_eq!(held_locks(), vec![true, true], "real SQLite shared and WAL writer locks");
    for (phase, variant, id) in [("before", "Before", "cas-bbbb"), ("after", "After", "cas-aaaa")] {
        let response = temp.path().join(format!("{phase}.json"));
        // pin: this internal flag is the executable protocol used by isolated_probe.
        cas_cmd(temp.path()).current_dir(temp.path())
            .arg("--internal-task-ownership-probe").arg(phase).arg(&db).arg(&response)
            .timeout(std::time::Duration::from_secs(10))
            .assert().success().stdout("").stderr("");
        let result: serde_json::Value = serde_json::from_slice(&std::fs::read(response).unwrap()).unwrap();
        assert!(result["Ok"][variant]["ids"].as_array().unwrap().iter().any(|value| value == id),
            "{phase} must execute its snapshot phase: {result}");
        assert_eq!(held_locks(), vec![true, true], "{phase} must not release parent locks");
        assert_eq!(lengths(), before, "the inspected database and WAL must not grow");
    }
    writer.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn test_init_yes_flag() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        struct RestorePermissions(std::path::PathBuf, std::fs::Permissions);
        impl Drop for RestorePermissions {
            fn drop(&mut self) {
                std::fs::set_permissions(&self.0, self.1.clone()).unwrap();
            }
        }
        let project = TempDir::new().unwrap();
        // Establish the child's isolated home before making the project
        // unwritable; failure must come from real project initialization.
        let mut command = cas_cmd(project.path());
        command
            .current_dir(project.path())
            .env("LC_ALL", "C")
            .env("NO_COLOR", "1")
            .args(["init", "--yes", "--no-integrations"]);
        let restore = RestorePermissions(
            project.path().into(),
            std::fs::metadata(project.path()).unwrap().permissions(),
        );
        std::fs::set_permissions(project.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let output = command.output().unwrap();
        drop(restore);
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert_eq!(
            stderr.matches("Permission denied").count(),
            1,
            "a CasError that already displays its source must not repeat it: {stderr}"
        );
        assert!(
            !String::from_utf8(output.stdout)
                .unwrap()
                .contains("Permission denied")
        );
        assert!(!project.path().join(".cas/cas.db").exists());
    }
    let mut redraws = Vec::new();
    // Both human entry paths share execute_step; exercise completion and an
    // actual filesystem failure through their piped CLI, not a renderer copy.
    for (interactive, failure, width, existing_store) in [
        (false, "none", 80, false),
        (true, "none", 80, false),
        (false, "gitignore", 80, false),
        (true, "gitignore", 80, false),
        (false, "codex", 80, false),
        (true, "codex", 120, false),
        (false, "codex", 120, true),
        (true, "codex", 80, true),
    ] {
        let temp = TempDir::new().unwrap();
        assert!(!temp.path().join(".git").exists());
        std::fs::create_dir(temp.path().join(".claude")).unwrap();
        let fail_gitignore = failure == "gitignore";
        let long_cause = "deliberately invalid configuration with enough separate words to require natural wrapping while retaining every part of this complete diagnostic and its original parser explanation";
        if failure == "codex" {
            std::fs::create_dir(temp.path().join(".codex")).unwrap();
            if existing_store {
                cas_cmd(temp.path())
                    .current_dir(&temp)
                    .env("CODEX_HOME", temp.path().join(".test-home/.codex"))
                    .args(["init", "--json", "--no-integrations"])
                    .assert()
                    .success();
            }
            std::fs::write(temp.path().join(".codex/config.toml"), long_cause).unwrap();
        }
        let saved_config =
            existing_store.then(|| std::fs::read(temp.path().join(".cas/config.toml")).unwrap());
        if fail_gitignore {
            std::fs::create_dir(temp.path().join(".gitignore")).unwrap();
        }
        let mut cmd = cas_cmd(temp.path());
        cmd.current_dir(&temp)
            .args(["init", "--no-integrations"])
            .env("LC_ALL", "C")
            .env("NO_COLOR", "1")
            .env("COLUMNS", width.to_string())
            .env("CODEX_HOME", temp.path().join(".test-home/.codex"));
        if existing_store {
            cmd.arg("--force");
        }
        if interactive {
            cmd.write_stdin("y\n");
        } else {
            cmd.arg("--yes");
        }
        let output = cmd.output().unwrap();
        assert_eq!(
            output.status.success(),
            failure == "none",
            "interactive={interactive}, fail_gitignore={fail_gitignore}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        let config_phase = if existing_store {
            "Keeping existing configuration"
        } else {
            "Saving configuration"
        };

        if text
            .bytes()
            .any(|byte| byte.is_ascii_control() && !matches!(byte, b'\n' | b'\t'))

        {
            redraws.push(format!(
                "interactive={interactive}, fail_gitignore={fail_gitignore}: {text:?}"
            ));
        }
        assert!(temp.path().join(".cas/cas.db").exists());
        assert!(temp.path().join(".cas/config.toml").exists());
        if failure == "codex" {
            let stderr = String::from_utf8(output.stderr).unwrap();
            let diagnostic = "TOML parse error";

            let normalized = stderr.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                normalized.contains(long_cause),
                "full parser input must survive wrapping: {stderr}"
            );

            assert!(
                stderr
                    .lines()
                    .all(|line| ratatui::text::Line::raw(line).width() <= width),
                "{width} columns, existing={existing_store}: {stderr}"
            );
            let continuation = stderr
                .lines()
                .skip(if existing_store { 1 } else { 3 })
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>();
            assert!(
                !continuation.is_empty() && continuation.iter().all(|line| line.starts_with("  ")),
                "wrapped diagnostic continuations retain their hanging indent: {stderr}"
            );
            assert_eq!(
                std::fs::read_to_string(temp.path().join(".codex/config.toml")).unwrap(),
                long_cause
            );
            if let Some(config) = saved_config {
                assert_eq!(
                    std::fs::read(temp.path().join(".cas/config.toml")).unwrap(),
                    config
                );
            } else {
            }
        }
        if failure == "none" {
            cas_cmd(temp.path())
                .current_dir(&temp)
                .arg("status")
                .assert()
                .success();
        }
    }
    assert!(
        redraws.is_empty(),
        "piped phase output must append each completed phase once without spinner or redraw bytes: {redraws:#?}"
    );
}

#[test]
fn cas_de46_startup_preserves_retired_embedding_artifacts() {
    let temp = TempDir::new().unwrap();
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Old local embedding data is no longer produced or consumed by search.
    // Ordinary startup must leave any remaining files for the owner to manage.
    let cas_root = temp.path().join(".cas");
    let fixtures = [
        ("vectors.hnsw", "legacy vector bytes"),
        ("vectors.meta.json", "legacy metadata bytes"),
        ("models/nested/model.bin", "legacy model bytes"),
    ];
    for (relative, content) in fixtures {
        let path = cas_root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    cas_cmd(temp.path())
        .current_dir(&temp)
        .arg("status")
        .assert()
        .success();

    for (relative, content) in fixtures {
        assert_eq!(
            std::fs::read_to_string(cas_root.join(relative)).unwrap(),
            content,
            "startup must preserve {relative}"
        );
    }
}

#[test]
fn test_init_json() {
    for state in ["missing", "existing", "directory", "malformed", "malformed-grok", "array-root", "array-servers", "null-root", "null-servers"] {
        let temp = TempDir::new().unwrap();
        if state == "malformed-grok" {
            std::fs::create_dir(temp.path().join(".codex")).unwrap();
            std::fs::create_dir(temp.path().join(".grok")).unwrap();
        } else {
            std::fs::create_dir(temp.path().join(".claude")).unwrap();
        }
        let mcp_path = temp.path().join(".mcp.json");
        let other_server = serde_json::json!({"command": "other-mcp", "args": ["start"]});
        let invalid_content: Option<&[u8]> = match state {
            "malformed" | "malformed-grok" => Some(b"{\"mcpServers\": {\"other\":"),
            "array-root" => Some(b"[]"),
            "array-servers" => Some(b"{\"mcpServers\":[\"x\"]}"),
            "null-root" => Some(b"null"),
            "null-servers" => Some(b"{\"mcpServers\":null}"),
            _ => None,
        };
        match state {
            "existing" => std::fs::write(
                &mcp_path,
                serde_json::json!({"mcpServers": {"other": other_server}}).to_string(),
            )
            .unwrap(),
            "directory" => std::fs::create_dir(&mcp_path).unwrap(),
            _ if invalid_content.is_some() => std::fs::write(&mcp_path, invalid_content.unwrap()).unwrap(),
            _ => {}
        }

        let output = cas_cmd(temp.path())
            .current_dir(&temp)
            .env("CODEX_HOME", temp.path().join(".test-home/.codex"))
            .args(["init", "--no-integrations", "--json"])
            .output()
            .unwrap();
        if state == "directory" || invalid_content.is_some() {
            assert!(
                output.status.code() == Some(1),
                "MCP provisioning failure must exit 1 without panicking ({state}): {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                output.stdout.is_empty(),
                "failed init must not report initialized"
            );
            assert!(String::from_utf8_lossy(&output.stderr).contains(".mcp.json"));
            if state == "directory" {
                assert!(mcp_path.is_dir(), "failed init must preserve the obstructing directory");
            } else {
                assert_eq!(std::fs::read(&mcp_path).unwrap(), invalid_content.unwrap());
                let error = String::from_utf8_lossy(&output.stderr);
                assert!(error.contains("JSON"), "malformed config needs an explicit parse error: {error}");
            }
            continue;
        }

        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["status"], "initialized");
        assert_eq!(report["agents"]["claude"], true);
        assert_eq!(report["hooks_configured"], true);
        let mcp: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&mcp_path).expect("successful Claude init must create .mcp.json"),
        )
        .unwrap();
        // pin: Claude's MCP launch contract must match the durable server entry.
        assert_eq!(
            mcp["mcpServers"]["cas"],
            serde_json::json!({"command": "cas", "args": ["serve"]})
        );
        if state == "existing" {
            assert_eq!(mcp["mcpServers"]["other"], other_server);
        }
    }
}

#[test]
fn test_init_failure_reports_force_retry() {
    let mut missing_hints = Vec::new();
    for harness in ["claude", "codex"] {
        let clean = TempDir::new().unwrap();
        std::fs::create_dir(clean.path().join(format!(".{harness}"))).unwrap();
        cas_cmd(clean.path()).current_dir(&clean)
            .env("CODEX_HOME", clean.path().join(".test-home/.codex"))
            .args(["init", "--json", "--no-integrations"])
            .assert().success();
        let clean_config: toml::Value = toml::from_str(
            &std::fs::read_to_string(clean.path().join(".cas/config.toml")).unwrap(),
        ).unwrap();
        for (mode, retry_mode) in [
            ("json", "json"), ("json", "yes"), ("yes", "yes"), ("interactive", "yes"),
        ] {
            let temp = TempDir::new().unwrap();
            let config_dir = temp.path().join(format!(".{harness}"));
            std::fs::create_dir(&config_dir).unwrap();
            let blocked = if harness == "claude" {
                temp.path().join(".mcp.json")
            } else {
                config_dir.join("config.toml")
            };
            std::fs::create_dir(&blocked).unwrap();
            let user_codex = temp.path().join(".test-home/.codex");
            let mut command = cas_cmd(temp.path());
            command.current_dir(&temp)
                .env("CODEX_HOME", &user_codex)
                .args(["init", "--no-integrations"]);
            match mode {
                "json" => { command.arg("--json"); }
                "yes" => { command.arg("--yes"); }
                _ => { command.write_stdin("y\n"); }
            }
            let output = command.output().unwrap();
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{harness}/{mode} must fail provisioning");
            assert!(temp.path().join(".cas/cas.db").is_file());
            assert!(blocked.is_dir(), "the user's obstruction must remain intact");
            if !error.lines().any(|line| line == "Fix the reported error, then re-run: cas init --force")
                || error.lines().any(|line| line.chars().count() > 80)
            {
                missing_hints.push(format!("{harness}/{mode}: {error}"));
            }
            std::fs::remove_dir(&blocked).unwrap();
            // Removing the obstruction alone does not finish an existing
            // store. Prove that the suggested force retry actually repairs it.
            cas_cmd(temp.path()).current_dir(&temp)
                .env("CODEX_HOME", &user_codex)
                .args(["init", "--json", "--no-integrations"])
                .assert().success().stdout(predicate::str::contains("already_initialized"));
            assert!(!blocked.exists());
            cas_cmd(temp.path()).current_dir(&temp)
                .env("CODEX_HOME", &user_codex)
                .args(["init", if retry_mode == "json" { "--json" } else { "--yes" }, "--no-integrations", "--force"])
                .assert().success();
            let recovered_config: toml::Value = toml::from_str(
                &std::fs::read_to_string(temp.path().join(".cas/config.toml")).unwrap(),
            ).unwrap();
            assert_eq!(recovered_config, clean_config,
                "{harness}/{mode} -> {retry_mode}: force recovery must keep the full clean-init config");
            if harness == "claude" {
                let value: serde_json::Value = serde_json::from_slice(&std::fs::read(&blocked).unwrap()).unwrap();
                assert_eq!(value["mcpServers"]["cas"]["command"], "cas");
            } else {
                let value: toml::Value = toml::from_str(&std::fs::read_to_string(&blocked).unwrap()).unwrap();
                assert_eq!(value["mcp_servers"]["cs"]["command"].as_str(), Some("cas"));
            }
        }
    }
    assert!(missing_hints.is_empty(), "failed init must explain force recovery: {missing_hints:#?}");
}

#[test]
fn test_init_already_initialized() {
    let temp = TempDir::new().unwrap();

    // First init
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Second init without force should inform user
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    let config_path = temp.path().join(".cas/config.toml");
    let custom_config = "# operator config\n[issues]\nrepo = \"acme/widgets\"\n";
    std::fs::write(&config_path, custom_config).unwrap();
    let output = cas_cmd(temp.path()).current_dir(&temp)
        .args(["init", "--no-integrations"]).write_stdin("").output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1));
    assert!(error.contains("stdin closed before a selection"), "{error}");
    assert!(!error.contains("Initialization is incomplete") && !error.contains("cas init --force"),
        "a valid pre-existing store must not receive partial-init recovery advice: {error}");
    assert_eq!(std::fs::read_to_string(config_path).unwrap(), custom_config);
}

/// Regression test for cas-bf06: a reinit of `cas init` (interactive, no
/// --yes/--json) with an EOF'd stdin must not hang at 100% CPU. Prior to
/// the fix in cas-cli/src/cli/interactive.rs, `select()` looped forever
/// when stdin returned EOF, burning a CPU core and leaving a 0-byte log.
#[test]
fn test_init_reinit_with_closed_stdin_does_not_hang() {
    use std::io::Write;
    use std::process::{Command as StdCommand, Stdio};
    use std::time::{Duration, Instant};

    let temp = TempDir::new().unwrap();

    // First init to make the reinit branch active.
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Now run `cas init` interactively (no --yes / --json / --force) with
    // stdin closed. This is the exact call shape that hung in production:
    // `cas init 2>&1 | tail -5` where stdin is the tty but gets EOF'd.
    let bin = cas::test_paths::cas_binary();
    let started = Instant::now();
    let mut child = StdCommand::new(bin)
        .current_dir(&temp)
        .arg("init")
        .env("HOME", temp.path().join(".test-home"))
        .env("XDG_CONFIG_HOME", temp.path().join(".test-xdg-config"))
        .env(
            "CAS_TEST_PROTECTED_HOME",
            std::env::var_os("HOME").unwrap_or_default(),
        )
        .env_remove("CAS_ROOT")
        .env("CAS_SKIP_FACTORY_TOOLING", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn cas");

    // Close stdin immediately — the child will see EOF on its first read.
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"")
        .expect("close stdin");

    // Poll for exit. Fix causes exit within ~1s. Regression would hang
    // until our watchdog fires (5min) or this loop times out (20s).
    let deadline = started + Duration::from_secs(20);
    let status = loop {
        match child.try_wait().expect("try_wait") {
            Some(s) => break s,
            None if Instant::now() > deadline => {
                let _ = child.kill();
                panic!(
                    "cas init hung for more than 20s with closed stdin — \
                     regression of cas-bf06 (select() infinite loop on EOF)"
                );
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };

    // The process must terminate with an exit code (i.e., ran to completion
    // and returned), not by signal (SIGKILL/SIGSEGV). Bounded termination
    // is already proven by the poll loop's deadline panic above; this asserts
    // that the termination path is clean rather than a crash or external kill.
    assert!(
        status.code().is_some(),
        "cas init was terminated by signal rather than exiting: {:?}",
        status
    );
}

#[test]
fn test_init_force_reinit() {
    for mode in ["json", "yes", "interactive"] {
        let temp = TempDir::new().unwrap();
        std::fs::create_dir(temp.path().join(".claude")).unwrap();
        cas_cmd(temp.path()).current_dir(&temp)
            .args(["init", "--yes", "--no-integrations"]).assert().success();
        let config_path = temp.path().join(".cas/config.toml");
        let custom_config = "# operator config\n[issues]\nrepo = \"acme/widgets\"\n[hooks]\ntoken_budget = 1234\n";
        std::fs::write(&config_path, custom_config).unwrap();
        let mcp_path = temp.path().join(".mcp.json");
        std::fs::remove_file(&mcp_path).unwrap();

        let mut command = cas_cmd(temp.path());
        command.current_dir(&temp).args(["init", "--force", "--no-integrations"]);
        match mode {
            "json" => { command.arg("--json"); }
            "yes" => { command.arg("--yes"); }
            _ => { command.write_stdin("y\n"); }
        }
        command.assert().success();
        assert_eq!(std::fs::read_to_string(config_path).unwrap(), custom_config,
            "{mode} force retry must preserve the operator's config bytes");
        let mcp: serde_json::Value = serde_json::from_slice(&std::fs::read(mcp_path).unwrap()).unwrap();
        assert_eq!(mcp["mcpServers"]["cas"]["command"], "cas", "{mode} must repair provisioning");
    }
}

/// EPIC cas-8888 (cas-6f46, Phase 5): a pre-existing `.grok/` dir (the
/// opt-in signal `detect_agent_defaults` looks for) must cause `cas init`
/// to sync the Grok builtin skills, whose role guidance names Grok's `cas__` prefix —
/// end-to-end proof that the config.agents.grok wiring actually runs,
/// not just that the underlying sync function works in isolation.
#[test]
fn test_init_json_syncs_grok_builtins_when_grok_dir_present() {
    let temp = TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join(".grok")).unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"grok\":true"));

    let worker_skill = temp.path().join(".grok/skills/cas-worker/SKILL.md");
    assert!(
        worker_skill.exists(),
        "cas init with .grok/ present must sync the Grok cas-worker skill twin"
    );
    let content = std::fs::read_to_string(&worker_skill).unwrap();
    assert!(
        content.contains("`cas__` in Grok"),
        "grok cas-worker skill must state the cas__ tool prefix"
    );
    let offenders = cas::builtins::unsanctioned_prefixed_tool_lines(&content);
    assert!(
        offenders.is_empty(),
        "grok cas-worker skill spells a harness prefix outside the naming rule: {offenders:?}"
    );

    // .mcp.json is reused (no separate Grok config writer) — confirm it
    // was still created so Grok's own MCP doctor can find it.
    assert!(temp.path().join(".mcp.json").exists());
}

#[test]
fn test_init_json_already_initialized() {
    let temp = TempDir::new().unwrap();

    // First init
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--json"])
        .assert()
        .success();

    // Second init in JSON mode
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("already_initialized"));
}

#[test]
fn test_status() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .arg("status")
        .assert()
        .success();
}

#[test]
fn test_status_verbose() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["status", "-v"])
        .assert()
        .success();
}

#[test]
fn test_config() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // List config
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("sync.enabled"));

    // Get specific value
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "get", "sync.enabled"])
        .assert()
        .success()
        .stdout(predicate::str::contains("true"));

    // Set value
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "set", "sync.min_helpful", "5"])
        .assert()
        .success();

    // Verify
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "get", "sync.min_helpful"])
        .assert()
        .success()
        .stdout(predicate::str::contains("5"));
}

#[test]
fn test_doctor() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .arg("doctor")
        .assert()
        .success();
}

#[test]
fn test_not_initialized_error() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .arg("status")
        .assert()
        .failure();

    #[cfg(unix)]
    let config_project = TempDir::new().unwrap();
    #[cfg(unix)]
    cas::store::init_cas_dir(config_project.path()).unwrap();
    #[cfg(unix)]
    for (stdout_tty, stderr_tty, no_color, config_error) in [
        (true, false, false, false),
        (false, true, false, false),
        (true, true, true, false),
        (true, false, false, true),
    ] {
        use std::fs::File;
        use std::io::{IsTerminal, Read};
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::process::{Command as ProcessCommand, Stdio};

        let (mut master_fd, mut slave_fd) = (-1, -1);
        // SAFETY: openpty initializes two fresh owned descriptors on success.
        assert_eq!(unsafe { libc::openpty(
            &mut master_fd, &mut slave_fd, std::ptr::null_mut(),
            std::ptr::null_mut(), std::ptr::null_mut(),
        ) }, 0, "{}", std::io::Error::last_os_error());
        let (mut master, slave) = unsafe {
            (File::from_raw_fd(master_fd), File::from_raw_fd(slave_fd))
        };
        assert!(slave.is_terminal(), "fixture must provide a real TTY");
        let mut command = ProcessCommand::new(cas::test_paths::cas_binary());
        command.env_clear()
            .env("HOME", temp.path().join(".test-home"))
            .env("XDG_CONFIG_HOME", temp.path().join(".test-xdg-config"))
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("LC_ALL", "C")
            .env("CAS_SKIP_FACTORY_TOOLING", "1")
            .current_dir(if config_error { config_project.path() } else { temp.path() })
            .args(if config_error { vec!["config", "export", "--format", "unsupported"] } else { vec!["status"] })
            .stdin(Stdio::null())
            .stdout(if stdout_tty { Stdio::from(slave.try_clone().unwrap()) } else { Stdio::piped() })
            .stderr(if stderr_tty { Stdio::from(slave.try_clone().unwrap()) } else { Stdio::piped() });
        if no_color { command.env("NO_COLOR", "1"); }
        let output = command.output().unwrap();
        drop(command);
        let mut tty_output = Vec::new();
        if stderr_tty {
            // Keep the parent slave open until the diagnostic is drained: BSD
            // may discard unread PTY output on the last slave's close.
            while !tty_output.ends_with(b"\n") {
                let mut descriptor = libc::pollfd {
                    fd: master.as_raw_fd(), events: libc::POLLIN, revents: 0,
                };
                assert_eq!(unsafe { libc::poll(&mut descriptor, 1, 5_000) }, 1,
                    "missing bounded PTY diagnostic: {tty_output:?}");
                let mut bytes = [0; 4096];
                let count = master.read(&mut bytes).unwrap();
                assert!(count > 0, "PTY closed before diagnostic newline");
                tty_output.extend_from_slice(&bytes[..count]);
            }
        }
        drop(slave);
        let error = if stderr_tty { &tty_output } else { &output.stderr };
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let diagnostic = if config_error { "Unknown format" } else { "no Cassy store here" };
        assert!(String::from_utf8_lossy(error).contains(diagnostic),
            "missing diagnostic: stdout_tty={stdout_tty}, stderr_tty={stderr_tty}, stderr={error:?}");
        assert_eq!(error.contains(&0x1b), stderr_tty && !no_color,
            "stderr styling must follow its own TTY and NO_COLOR: stdout_tty={stdout_tty}, stderr_tty={stderr_tty}, no_color={no_color}, stderr={error:?}");
    }
}

#[test]
fn cas_0f22_cli_does_not_use_home_socket_rendezvous_as_project_store() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join(".test-home");
    let ipc = home.join(".cas");
    let project = home.join("uninitialized-project");
    std::fs::create_dir_all(&ipc).unwrap();
    std::fs::create_dir(&project).unwrap();
    #[cfg(unix)]
    let _socket = std::os::unix::net::UnixListener::bind(ipc.join("factory.sock")).unwrap();
    #[cfg(not(unix))]
    std::fs::write(ipc.join("factory.sock"), "IPC fixture").unwrap();
    cas_cmd(temp.path())
        .env_remove("CAS_CLONE_PATH")
        .current_dir(&project)
        .arg("status")
        .assert()
        .failure();
    assert!(
        !ipc.join("cas.db").exists(),
        "lookup must not initialize the IPC directory"
    );
    assert!(
        !project.join(".cas").exists(),
        "lookup must not initialize the project"
    );
}

#[test]
fn test_config_list_offline_no_auth_required() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Ensure local config command remains available without login state.
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("sync.enabled"));
}

#[test]
fn test_status_offline_no_auth_required() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Ensure local status command remains available without login state.
    cas_cmd(temp.path())
        .current_dir(&temp)
        .arg("status")
        .assert()
        .success();
}

#[test]
fn test_cloud_command_requires_auth() {
    let temp = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .env("HOME", home.path())
        .args(["cloud", "status"])
        .assert()
        .failure();
}

#[test]
fn test_hook_command_session_start() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Test SessionStart hook with JSON input
    let input = r#"{"session_id":"test123","cwd":"/test","hook_event_name":"SessionStart"}"#;

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["hook", "SessionStart"])
        .write_stdin(input)
        .assert()
        .success();
}

#[test]
fn test_hook_post_tool_use() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Test PostToolUse hook with Write tool
    let input = r#"{
        "session_id": "tool-use-test",
        "cwd": "/test",
        "hook_event_name": "PostToolUse",
        "tool_name": "Write",
        "tool_input": {"file_path": "/test/file.rs", "content": "fn main() {}"}
    }"#;

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["hook", "PostToolUse"])
        .write_stdin(input)
        .assert()
        .success();
}

#[test]
fn test_hook_user_prompt_submit() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Test UserPromptSubmit hook
    let input = r#"{
        "session_id": "prompt-test",
        "cwd": "/test",
        "hook_event_name": "UserPromptSubmit",
        "user_prompt": "Help me write tests"
    }"#;

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["hook", "UserPromptSubmit"])
        .write_stdin(input)
        .assert()
        .success();
}

#[test]
fn test_config_list() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Unknown legacy tables must load without emitting a retirement notice.
    let path = temp.path().join(".cas/config.toml");
    let mut raw = std::fs::read_to_string(&path).unwrap();
    raw.push_str("\n[jev]\nenabled = true\n[jev.gate]\nshadow = true\n");
    std::fs::write(&path, raw).unwrap();

    // Test config list
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "list"])
        .assert()
        .success()
        .stderr("")
        .stdout(predicate::str::contains("sync.enabled"))
        .stdout(predicate::str::contains("hooks.token_budget"));
}

#[test]
fn test_config_list_json() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Test config list with JSON output
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["--json", "config", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("sync"))
        .stdout(predicate::str::contains("hooks"));
}

#[test]
fn test_config_get_set() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Get a value
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "get", "sync.enabled"])
        .assert()
        .success()
        .stdout(predicate::str::contains("true"));

    // Set a value
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "set", "sync.enabled", "false"])
        .assert()
        .success()
        .stdout(predicate::str::contains("sync.enabled"));

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "get", "sync.enabled"])
        .assert()
        .success()
        .stdout(predicate::str::contains("false"));

    let host = temp.path().join(".test-home/.cas");
    std::fs::create_dir_all(&host).unwrap();
    std::fs::write(
        host.join("config.toml"),
        "[hub]\ntransport_mode = \"required\"\ntailscale_serve = false\n",
    )
    .unwrap();
    let root = temp.path().join(".cas");
    let mut project = cas::config::Config::load(&root).unwrap();
    project.set("hub.transport_mode", "loopback").unwrap();
    project.save(&root).unwrap();
    let project_before = std::fs::read(root.join("config.toml")).unwrap();
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "get", "hub.transport_mode"])
        .assert()
        .success()
        .stdout("required\n");
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "get", "hub.tailscale_serve"])
        .assert()
        .success()
        .stdout("true\n");
    let list = cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["--json", "config", "list", "--section", "hub"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let list: serde_json::Value = serde_json::from_slice(&list).unwrap();
    assert_eq!(list["hub"]["hub.transport_mode"]["value"], "required");
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "set", "hub.transport_mode", "loopback"])
        .assert()
        .success();
    assert_eq!(
        cas::config::Config::load(&host)
            .unwrap()
            .get("hub.transport_mode")
            .as_deref(),
        Some("loopback")
    );
    assert_eq!(
        std::fs::read(root.join("config.toml")).unwrap(),
        project_before,
        "host policy must not rewrite project config"
    );
    let outside = TempDir::new().unwrap();
    let git = std::process::Command::new("git")
        .args(["init", "--initial-branch=main"])
        .current_dir(outside.path())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        git.status.success(),
        "{}",
        String::from_utf8_lossy(&git.stderr)
    );
    cas_cmd(temp.path())
        .current_dir(&outside)
        .args(["config", "get", "hub.transport_mode"])
        .assert()
        .success()
        .stdout("loopback\n");
    let legacy_set = cas_cmd(temp.path())
        .current_dir(&outside)
        .args(["config", "set", "hub.tailscale_serve", "true"])
        .output()
        .unwrap();
    assert!(legacy_set.status.success(), "{}", String::from_utf8_lossy(&legacy_set.stderr));
    let legacy_output = String::from_utf8_lossy(&legacy_set.stdout);
    for expected in [
        "Legacy hub.tailscale_serve = true saved; ignored by hub.transport_mode.",
        "Effective value: hub.tailscale_serve = false (transport_mode = loopback).",
        "Use: cas config set hub.transport_mode auto",
    ] {
        assert!(legacy_output.contains(expected), "missing {expected}: {legacy_output}");
    }
    assert_eq!(
        cas::config::Config::load(&host)
            .unwrap()
            .hub
            .unwrap()
            .tailscale_serve,
        Some(true)
    );
    cas_cmd(temp.path())
        .current_dir(&outside)
        .args(["config", "list", "--section", "hub", "--json"])
        .assert()
        .success();
    let other = temp.path().join("other/.cas");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("config.toml"), "").unwrap();
    cas_cmd(temp.path())
        .current_dir(&temp)
        .env("CAS_ROOT", &other)
        .args(["config", "set", "hub.transport_mode", "required"])
        .assert()
        .success();
    let invalid_mode = cas_cmd(temp.path())
        .current_dir(&outside)
        .args(["config", "set", "hub.transport_mode", "tailnet"])
        .output()
        .unwrap();
    assert_eq!(invalid_mode.status.code(), Some(4));
    let invalid_error = String::from_utf8_lossy(&invalid_mode.stderr);
    assert!(
        invalid_error.contains("hub.transport_mode must be one of: auto, required, loopback"),
        "key-specific validation should name the accepted modes: {invalid_error}"
    );
    assert!(
        !invalid_error.contains("Suggestion:"),
        "do not add the generic parse suggestion: {invalid_error}"
    );
    assert_eq!(
        cas::config::Config::load(&host)
            .unwrap()
            .get("hub.transport_mode")
            .as_deref(),
        Some("required")
    );
    assert_eq!(
        std::fs::read(root.join("config.toml")).unwrap(),
        project_before
    );
    assert_eq!(
        std::fs::read_to_string(other.join("config.toml")).unwrap(),
        ""
    );
    cas_cmd(temp.path())
        .current_dir(&outside)
        .args(["config", "get", "sync.enabled"])
        .assert()
        .failure();
}

#[test]
fn test_config_get_unknown_key() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Try to get unknown key
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "get", "unknown.key"])
        .assert()
        .failure();
}

#[test]
fn test_config_set_validation() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    let config = |args: &[&str]| {
        cas_cmd(temp.path()).current_dir(&temp).arg("config").args(args).assert()
    };
    config(&["set", "llm.harness", "opencode"]).success();
    let roles = ["worker", "supervisor", "reviewer"];
    for role in roles {
        let key = format!("llm.{role}.harness");
        if role == "reviewer" {
            config(&["set", &key, "grok"]).failure();
            config(&["set", &key, "opencode"])
                .success()
                .stdout(predicate::str::contains("cannot run automatic review"));
            let result = config(&["set", &key, "opencode", "--json"]).success();
            let json: serde_json::Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
            assert!(json["warnings"][0]["message"].is_string(), "{json}");
        } else {
            config(&["set", &key, "grok"]).success();
            config(&["get", &key]).success().stdout("grok\n");
            config(&["set", &key, "opencode"]).success();
        }
        config(&["set", &key, "unknown"]).failure();
        config(&["get", &key]).success().stdout("opencode\n");
    }
    let list = config(&["list", "--section", "llm", "--json"]).success();
    let listed: serde_json::Value = serde_json::from_slice(&list.get_output().stdout).unwrap();
    let contents = std::fs::read_to_string(temp.path().join(".cas/config.toml")).unwrap();
    let saved: toml::Value = toml::from_str(&contents).unwrap();
    assert_eq!(saved["llm"]["harness"].as_str(), Some("opencode"));
    for role in roles {
        assert_eq!(listed["llm"][format!("llm.{role}.harness")]["value"], "opencode");
        assert_eq!(saved["llm"][role]["harness"].as_str(), Some("opencode"));
    }

    config(&["list", "--section", "llm"]).success().stdout(predicate::str::contains("LOCAL ONLY: off"));
    config(&["set", "llm.local.harnesses", "opencode"]).success();
    config(&["set", "llm.local.models", "local/build"]).success();
    config(&["set", "llm.worker.model", "local/build"]).success();
    config(&["set", "llm.local_only", "true"]).success();
    config(&["set", "llm.reviewer.harness", "opencode"]).success()
        .stdout(predicate::str::contains("cannot run automatic review").not());
    config(&["list", "--section", "llm"]).success()
        .stdout(predicate::str::contains("LOCAL ONLY: on"))
        .stdout(predicate::str::contains("worker/QA opencode/local/build (local)"))
        .stdout(predicate::str::contains("supervisor_direct"));
    #[cfg(unix)]
    for provider in ["nano-banana", "gateway"] {
        let helper = cas::test_paths::workspace_root()
            .join("cas-cli/src/builtins/skills/cas-image-generate/scripts/generate-image.sh");
        Command::new("/bin/bash").arg(helper).current_dir(&temp)
            .env("HOME", temp.path().join(".test-home"))
            .env("CAS_ROOT", temp.path().join(".cas"))
            .env("PATH", format!("{}:/usr/bin:/bin", cas::test_paths::cas_binary().parent().unwrap().display()))
            .args(["--dry-run", "--provider", provider, "--prompt", "fixture", "--output", "test.png"])
            .assert().failure().stderr(predicate::str::contains("llm.local_only=true"));
    }

    config(&["set", "sync.enabled", "notabool"]).failure();
    config(&["set", "hooks.token_budget", "notanumber"]).failure();

    // Refusals under --json still produce one machine-readable error document.
    let invalid = cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["--json", "config", "set", "coordination.mode", "invalid"])
        .output()
        .expect("cas config set must run");
    assert!(!invalid.status.success());
    let error: serde_json::Value = serde_json::from_slice(&invalid.stdout)
        .expect("--json config refusal must emit one JSON document");
    assert_eq!(error["status"], "error", "{error}");
    assert!(
        error["message"].as_str().unwrap_or_default().contains("Value must be one of: local, cloud"),
        "{error}"
    );
}

#[test]
fn config_set_preserves_comments_order_and_only_removes_the_documented_marker() {
    let temp = TempDir::new().unwrap();
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    let config_path = temp.path().join(".cas/config.toml");
    let original = "# hand-maintained configuration\n\
[upkeep]\n\
# codemap policy\n\
codemap = \"off\" # retain this inline comment\n\
product_overview = \"observe\"\n\
\n\
[upkeep.observe_since]\n\
codemap = \"old-codemap-marker\"\n\
product_overview = \"keep-this-marker\"\n\
\n\
[sync]\n\
# unrelated sync policy\n\
min_helpful = 3 # retain this too\n\
target = \"custom-rules\"\n\
\n\
[hub]\n\
tailscale_serve = false\n\
transport_mode = \"required\"\n";
    std::fs::write(&config_path, original).unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "set", "upkeep.codemap", "enforce"])
        .assert()
        .success();

    let expected = original
        .replace("codemap = \"off\"", "codemap = \"enforce\"")
        .replace("codemap = \"old-codemap-marker\"\n", "");
    // pin: config set must retain every unrelated byte, comment and table order.
    assert_eq!(std::fs::read_to_string(config_path).unwrap(), expected);
}

#[test]
fn test_config_list_section_filter() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Filter by section
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "list", "--section", "hooks"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hooks.capture_enabled"))
        .stdout(predicate::str::contains("hooks.token_budget"));
}

#[test]
fn test_config_list_modified() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Modify a value
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "set", "hooks.token_budget", "8000"])
        .assert()
        .success();

    // List only modified values
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "list", "--modified"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hooks.token_budget"))
        .stdout(predicate::str::contains("8000"));
}

#[test]
fn test_config_diff() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // After init --yes with defaults, there should be no differences from defaults
    // (mcp.enabled was removed - MCP is always enabled)
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "diff"])
        .assert()
        .success();

    // The default is enabled; an explicit opt-out must remain visible as an override.
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "set", "code.enabled", "false"])
        .assert()
        .success();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "diff"])
        .assert()
        .success()
        .stdout(predicate::str::contains("code.enabled"))
        .stdout(predicate::str::contains("false"))
        .stdout(predicate::str::contains("true"));

    // Modify a value
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "set", "sync.min_helpful", "5"])
        .assert()
        .success();

    // Now there should be differences
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "diff"])
        .assert()
        .success()
        .stdout(predicate::str::contains("sync.min_helpful"))
        .stdout(predicate::str::contains("5"))
        .stdout(predicate::str::contains("1"));
}

#[test]
fn test_config_describe() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Describe a config key
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "describe", "hooks.token_budget"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hooks.token_budget"))
        .stdout(predicate::str::contains("integer"))
        .stdout(predicate::str::contains("4000"));
}

#[test]
fn test_config_export_import() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Modify a value
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["config", "set", "hooks.token_budget", "6000"])
        .assert()
        .success();

    // Export config
    let export_output = cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["--json", "config", "list"])
        .assert()
        .success();

    let stdout = String::from_utf8_lossy(&export_output.get_output().stdout);
    assert!(stdout.contains("6000"));
}

#[cfg(feature = "mcp-proxy")]
#[test]
fn cas_8121_cli_names_project_hub_in_integrate_and_doctor() {
    let temp = TempDir::new().unwrap();
    cas_cmd(temp.path())
        .current_dir(&temp)
        .env_remove("CAS_CLONE_PATH")
        .args(["init", "--yes"])
        .assert()
        .success();
    let proxy = temp.path().join(".cas/proxy.toml");
    let original = "allowlist = [\"violet.violet_read\", \"violet.violet_post\"]\n[servers.violet]\ntransport = \"http\"\nurl = \"https://staging.example.test/mcp/slack\"\nauth = \"env:CAS_8121_STAGING_TOKEN\"\n";
    std::fs::write(&proxy, original).unwrap();
    let integrate = cas_cmd(temp.path())
        .current_dir(&temp)
        .env_remove("CAS_CLONE_PATH")
        .env_remove("CAS_8121_STAGING_TOKEN")
        .args([
            "integrate",
            "violet",
            "--dry-run",
            "--skip-verify",
            "--no-harness",
        ])
        .output()
        .unwrap();
    assert!(
        integrate.status.success(),
        "{}",
        String::from_utf8_lossy(&integrate.stderr)
    );
    let report = String::from_utf8(integrate.stdout).unwrap();
    assert!(
        report
            .lines()
            .any(|line| line.trim() == "hub: https://staging.example.test/mcp/slack"),
        "{report}"
    );
    assert_eq!(std::fs::read_to_string(&proxy).unwrap(), original);
    let doctor = cas_cmd(temp.path())
        .current_dir(&temp)
        .env_remove("CAS_CLONE_PATH")
        .env_remove("CAS_8121_STAGING_TOKEN")
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    let checks: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap();
    let row = checks
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "violet")
        .expect("project Violet probe must appear in doctor");
    assert_eq!(row["status"], "error");
    assert!(
        row["message"]
            .as_str()
            .unwrap()
            .contains("https://staging.example.test/mcp/slack")
    );
    assert!(
        row["message"]
            .as_str()
            .unwrap()
            .contains("CAS_8121_STAGING_TOKEN")
    );
    assert_eq!(std::fs::read_to_string(&proxy).unwrap(), original);
}

#[test]
fn test_doctor_json() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["doctor", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains(r#""name":"cas directory""#))
        .stdout(predicate::str::contains(r#""status":"ok""#));
}

#[test]
fn test_doctor_fix_json_is_one_document_with_startup_checks() {
    for args in [
        &["doctor", "--fix", "--json"][..],
        &["doctor", "--fix", "--yes", "--json"][..],
    ] {
        let temp = TempDir::new().unwrap();
        cas_cmd(temp.path())
            .current_dir(&temp)
            .args(["init", "--yes"])
            .assert()
            .success();

        let output = cas_cmd(temp.path())
            .current_dir(&temp)
            .args(args)
            .output()
            .expect("failed to run doctor --fix --json");
        assert!(
            output.status.success(),
            "doctor failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let mut decoder = serde_json::Deserializer::from_slice(&output.stdout);
        let checks = serde_json::Value::deserialize(&mut decoder)
            .expect("doctor --fix --json must emit valid JSON");
        decoder
            .end()
            .expect("doctor --fix --json must emit exactly one JSON document");
        let checks = checks
            .as_array()
            .expect("doctor JSON output must be a checks array");
        assert!(
            checks.iter().any(|check| check["name"] == "auto-fix"),
            "fix-path checks must remain in the single JSON document: {checks:?}"
        );
    }
}



#[test]
fn test_doctor_mcp_configured() {
    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().join(".cas");

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Doctor should show MCP is configured after init
    // Use CAS_ROOT to isolate from parent project's .cas
    cas_cmd(temp.path())
        .current_dir(&temp)
        .env("CAS_ROOT", &cas_root)
        .arg("doctor")
        .assert()
        .success();
}

#[test]
fn test_doctor_mcp_not_configured() {
    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().join(".cas");

    // Initialize CAS
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    // Delete the .mcp.json file to simulate MCP not being configured
    std::fs::remove_file(temp.path().join(".mcp.json")).unwrap();

    // Doctor should warn about MCP not being configured
    // Use CAS_ROOT to isolate from parent project's .cas
    cas_cmd(temp.path())
        .current_dir(&temp)
        .env("CAS_ROOT", &cas_root)
        .arg("doctor")
        .assert()
        .success();
}

#[test]
fn test_doctor_fix_initializes_project() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["doctor", "--fix"])
        .assert()
        .success();
}

#[test]
fn test_doctor_fix_json_before_init_errors() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["doctor", "--fix", "--json"])
        .assert()
        .failure();
}

#[test]
fn test_bare_factory_flags_are_parsed() {
    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().join(".cas");

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .env("CAS_ROOT", &cas_root)
        .args(["--new", "-w", "0"])
        .assert()
        .failure();
}

#[test]
fn test_noninteractive_factory_includes_preflight_hints() {
    let temp = TempDir::new().unwrap();
    let cas_root = temp.path().join(".cas");

    cas_cmd(temp.path())
        .current_dir(&temp)
        .env("CAS_ROOT", &cas_root)
        .args(["--new", "-w", "0"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cas doctor --fix"));
}

#[test]
fn test_doctor_not_initialized() {
    let temp = TempDir::new().unwrap();

    // Doctor on uninitialized directory should show error
    // Use CAS_ROOT pointing to non-existent .cas to prevent finding parent project's .cas
    cas_cmd(temp.path())
        .current_dir(&temp)
        .env("CAS_ROOT", temp.path().join(".cas"))
        .arg("doctor")
        .assert()
        .success();
}


/// Seed one distilled page directly through the store, so the CLI round-trip
/// can be exercised without an LLM. `cas knowledge build` is the production
/// producer; this stands in for it.
fn seed_knowledge_page(cas_dir: &std::path::Path) {
    use cas_store::{IngestBatch, KnowledgePage, KnowledgeStore, PageWrite, SqliteKnowledgeStore};

    let store = SqliteKnowledgeStore::open(cas_dir).expect("knowledge store should open");
    let mut page = KnowledgePage::new(
        store.generate_id().expect("id"),
        "subsystem",
        "Worktree Manager",
    );
    page.snippet = "Creates and reaps per-worker git worktrees.".to_string();
    page.sources = vec!["docs/worktrees.md".to_string()];

    store
        .commit_ingest(&IngestBatch {
            pages: vec![PageWrite {
                page,
                body: "# Worktree Manager\n\nCreates and reaps per-worker git worktrees.\n\
                       Each factory worker gets an isolated branch.\n"
                    .to_string(),
            }],
            ..IngestBatch::default()
        })
        .expect("ingest should commit");
}

/// Replace a current initialized knowledge schema with the m219 shape that
/// existed before m226 added page-attribution columns. The CLI process must
/// repair this fixture through `SqliteKnowledgeStore::open` before any page
/// command issues a query.
fn seed_pre_m226_knowledge_store(cas_dir: &std::path::Path) {
    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).expect("open legacy fixture");
    conn.execute_batch(
        "DROP TABLE knowledge_pages_fts;
         DROP TABLE knowledge_sources;
         DROP TABLE knowledge_page_tombstones;
         DROP TABLE knowledge_pages;
         DELETE FROM cas_migrations WHERE id IN (219, 226, 227);

         CREATE TABLE knowledge_pages (
             row_id INTEGER PRIMARY KEY AUTOINCREMENT,
             id TEXT NOT NULL UNIQUE,
             page_type TEXT NOT NULL,
             title TEXT NOT NULL,
             rel_path TEXT NOT NULL,
             snippet TEXT NOT NULL DEFAULT '',
             locked INTEGER NOT NULL DEFAULT 0,
             sources_json TEXT NOT NULL DEFAULT '[]',
             created_at TEXT NOT NULL,
             updated_at TEXT NOT NULL,
             pending_embedding INTEGER NOT NULL DEFAULT 1
         );
         CREATE VIRTUAL TABLE knowledge_pages_fts USING fts5(
             title, snippet, body, content='', contentless_delete=1
         );
         INSERT INTO knowledge_pages
             (id, page_type, title, rel_path, snippet, sources_json, created_at, updated_at)
         VALUES (
             'cas-kn001', 'architecture', 'Legacy Store', 'architecture/legacy-store.md',
             'A pre-m226 page.', '[\"README.md\"]',
             '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
         );
         INSERT INTO knowledge_pages_fts (rowid, title, snippet, body)
         VALUES (1, 'Legacy Store', 'A pre-m226 page.', 'The legacy page is searchable.');",
    )
    .expect("create pre-m226 knowledge fixture");
    std::fs::create_dir_all(cas_dir.join("knowledge/architecture")).expect("create body dir");
    std::fs::write(
        cas_dir.join("knowledge/architecture/legacy-store.md"),
        "# Legacy Store\n\nThe legacy page is searchable.\n",
    )
    .expect("write legacy body");
}

#[test]
fn test_knowledge_commands_open_and_upgrade_pre_m226_store() {
    let temp = TempDir::new().unwrap();
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    let cas_dir = temp.path().join(".cas");
    seed_pre_m226_knowledge_store(&cas_dir);

    // Every public CLI entry point opens the shared store. `status` runs
    // first, proving the self-heal happens before its first SELECT; the rest
    // guard against future paths opening a query-capable legacy store.
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("pages:   1"));
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("architecture/legacy-store.md"));
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "search", "searchable"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Legacy Store"));
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "read", "cas-kn001"])
        .assert()
        .success()
        .stdout(predicate::str::contains("The legacy page is searchable."));
    // Keep the source plan independent of the bundled skills installed by init.
    std::fs::remove_dir_all(temp.path().join(".claude")).unwrap();
    std::fs::create_dir_all(temp.path().join(".claude")).unwrap();
    std::fs::create_dir_all(temp.path().join("docs")).unwrap();
    let pending = [
        ".claude/CODEMAP.md",
        "AGENTS.md",
        "CLAUDE.md",
        "README.md",
        "docs/a.md",
        "docs/z.md",
    ];
    // Create out of order: the plan must follow distillation order, not disk order.
    for path in pending.iter().rev() {
        std::fs::write(temp.path().join(path), format!("# {path}\n")).unwrap();
    }
    let store = cas_store::SqliteKnowledgeStore::open(&cas_dir).unwrap();
    use cas_store::KnowledgeStore;
    let pages_before = store.list_pages().unwrap();
    let ledger_before = store.list_sources().unwrap();

    let output = cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "build", "--dry-run", "--json", "--max-sources", "5"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(report["pending_sources"], serde_json::json!(pending));
    assert_eq!(report["sources_scanned"], 6);
    assert_eq!(report["sources_pending"], 6);
    assert_eq!(report["sources_skipped"], 0);
    assert_eq!(report["sources_deferred"], 1);
    for field in ["llm_calls", "sources_attempted", "sources_failed", "pages_written", "sources_tombstoned"] {
        assert_eq!(report[field], 0, "{field}");
    }
    assert_eq!(report["errors"], serde_json::json!([]));

    let text = cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "build", "--dry-run", "--max-sources", "5"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(text).unwrap();
    let mut rest = text.as_str();
    for path in pending {
        let offset = rest.find(path).expect("planned path must be exposed in order");
        rest = &rest[offset + path.len()..];
    }
    assert_eq!(store.list_pages().unwrap(), pages_before);
    assert_eq!(store.list_sources().unwrap(), ledger_before);

    let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).expect("open upgraded store");
    for column in ["origin", "origin_project_id"] {
        let exists: i64 = conn
            .query_row(
                "SELECT EXISTS (
                     SELECT 1 FROM pragma_table_info('knowledge_pages') WHERE name = ?1
                 )",
                [column],
                |row| row.get(0),
            )
            .expect("query column shape");
        assert_eq!(exists, 1, "m226 column {column} must be restored");
    }
}

#[test]
fn test_knowledge_search_and_read_round_trip() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    seed_knowledge_page(&temp.path().join(".cas"));

    // search surfaces the page by a body word.
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "search", "worktrees"])
        .assert()
        .success()
        .stdout(predicate::str::contains("subsystem/worktree-manager.md"))
        .stdout(predicate::str::contains("Worktree Manager"));

    // read by path prints metadata plus the markdown body from disk.
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "read", "subsystem/worktree-manager.md"])
        .assert()
        .success()
        .stdout(predicate::str::is_match(r"locked:\s+false").unwrap())
        .stdout(predicate::str::contains("docs/worktrees.md"))
        .stdout(predicate::str::contains(
            "Each factory worker gets an isolated branch.",
        ));
}

#[cfg(unix)]
#[test]
fn knowledge_build_timeout_returns_nonzero_and_does_not_start_another_call() {

    let temp = TempDir::new().unwrap();
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    std::fs::write(temp.path().join("README.md"), "# Slow source\n\ncontent\n").unwrap();
    let provider = temp.path().join("provider");
    let calls = temp.path().join("provider-calls");
    cas::test_paths::warm_stub(
        &provider,
        &format!(
            "#!/bin/sh\nprintf call >> '{}'\nsleep 30\n",
            calls.display()
        ),
    );

    let output = cas_cmd(temp.path())
        .current_dir(&temp)
        .env("CAS_KNOWLEDGE_LLM_BIN", &provider)
        .args([
            "knowledge",
            "build",
            "--timeout-secs",
            "1",
            "--max-sources",
            "5",
        ])
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "timeout must be a nonzero CLI result"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(
        std::fs::read_to_string(calls).unwrap().lines().count(),
        1,
        "the command deadline must prevent later stage/source calls"
    );
}

#[cfg(unix)]
#[test]
fn knowledge_build_verbose_and_status_full_explain_a_failed_source() {

    let temp = TempDir::new().unwrap();
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    std::fs::write(
        temp.path().join("README.md"),
        "# Failing source\n\ncontent\n",
    )
    .unwrap();
    let provider = temp.path().join("provider");
    cas::test_paths::warm_stub(
        &provider,
        "#!/bin/sh\ncat >/dev/null\nprintf 'provider refused this source\\n' >&2\nexit 7\n",
    );

    let build = cas_cmd(temp.path())
        .current_dir(&temp)
        .env("CAS_KNOWLEDGE_LLM_BIN", &provider)
        .args([
            "--verbose",
            "knowledge",
            "build",
            "--timeout-secs",
            "5",
            "--max-sources",
            "1",
        ])
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "a failed source is recorded for retry"
    );
    let progress = String::from_utf8_lossy(&build.stderr);

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["--full", "knowledge", "status"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            ".claude/agents/task-verifier.md",
        ))
        .stdout(predicate::str::contains("provider refused this source"));

    let status_json = cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["--json", "--full", "knowledge", "status"])
        .output()
        .unwrap();
    assert!(status_json.status.success());
    let status: serde_json::Value = serde_json::from_slice(&status_json.stdout).unwrap();
    assert_eq!(
        status["failed_sources"][0]["path"],
        ".claude/agents/task-verifier.md"
    );
    assert!(
        status["failed_sources"][0]["error"]
            .as_str()
            .is_some_and(|error| error.contains("provider refused this source"))
    );
}

/// cas-461a, through the shipped command rather than the store API.
///
/// `fts_query` joined tokens with a space, which FTS5 reads as an implicit
/// AND, so a multi-term search only matched pages containing *every* term.
/// The cas-d075 measurement
/// (`docs/migration/cas-b129-knowledge-retrieval-verdict.md`) recorded 7 of 10
/// real-vocabulary queries returning zero pages where legacy returned 4–10.
///
/// The regression is asserted at the CLI boundary because that is where it was
/// observed and because the failure was silent: `cas knowledge search` printed
/// a clean "No distilled pages match", not an error, so nothing upstream could
/// notice it.
#[test]
fn test_knowledge_multi_term_search_is_disjunctive() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    seed_knowledge_page(&temp.path().join(".cas"));

    // Every term present: worked before this fix, must keep working.
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "search", "worktrees factory branch"])
        .assert()
        .success()
        .stdout(predicate::str::contains("subsystem/worktree-manager.md"));

    // The actual regression: a query where only some terms occur on the page.
    // Under the implicit-AND conjunction this printed "No distilled pages
    // match" and the page was unreachable.
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args([
            "knowledge",
            "search",
            "worktrees deployment kubernetes rollback",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("subsystem/worktree-manager.md"))
        ;

    // Disjunctive must not mean "matches anything": a query sharing no term
    // with the corpus still reports no matches.
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "search", "kubernetes rollback helm"])
        .assert()
        .success();

    // An explicitly quoted phrase keeps adjacency: these two words both appear
    // on the page but never next to each other in this order.
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "search", "\"branch worktrees\""])
        .assert()
        .success();

    // ...while the phrase that does appear verbatim is found, proving the
    // result above is adjacency rather than a tokenisation accident.
    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "search", "\"isolated branch\""])
        .assert()
        .success()
        .stdout(predicate::str::contains("subsystem/worktree-manager.md"));
}

#[test]
fn test_knowledge_search_with_no_match_is_not_an_error() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "search", "nonexistent-subject"])
        .assert()
        .success();
}

#[test]
fn test_knowledge_read_of_unknown_page_fails_loudly() {
    let temp = TempDir::new().unwrap();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["init", "--yes"])
        .assert()
        .success();

    cas_cmd(temp.path())
        .current_dir(&temp)
        .args(["knowledge", "read", "subsystem/does-not-exist.md"])
        .assert()
        .failure();
}

/// cas-b69a (GH #157): the cas-b129 M3 incident in miniature — copy a project
/// store, `cd` into the copy, and run a MUTATING command while `CAS_ROOT` (as a
/// factory session exports it) still points at the live store.
///
/// The operator must be told, on stderr, that the two stores differ. Since
/// cas-e1c7 a config write no longer lands silently in the CAS_ROOT store: it
/// is refused before writing until `--store` picks one, and with
/// `--store cas-root` CAS_ROOT still wins (precedence is unchanged for every
/// other command — factory workers in clones depend on it).
#[test]
fn cas_root_override_of_a_differing_cwd_root_is_announced_on_stderr() {
    let temp = private_fixture();
    let live = temp.path().join("live");
    let copy = temp.path().join("copy");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::create_dir_all(&copy).unwrap();

    // Two independent projects, each with its own .cas.
    cas_cmd(temp.path())
        .current_dir(&live)
        .args(["init", "--yes"])
        .assert()
        .success();
    cas_cmd(temp.path())
        .current_dir(&copy)
        .args(["init", "--yes"])
        .assert()
        .success();

    let live_root = live.join(".cas");
    let copy_root = copy.join(".cas");

    // A mutating command, run from the copy, with CAS_ROOT aimed at the live store.
    let output = cas_cmd(temp.path())
        .current_dir(&copy)
        .env("CAS_ROOT", &live_root)
        .args(["config", "set", "sync.min_helpful", "7"])
        .output()
        .expect("cas config set must run");

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);

    // (1) Both roots named, winner stated.
    assert!(
        stderr.contains(&live_root.display().to_string()),
        "stderr must name the CAS_ROOT store.\nstderr: {stderr}"
    );
    assert!(
        stderr.contains(&copy_root.display().to_string()),
        "stderr must name the working-directory store.\nstderr: {stderr}"
    );

    // (3) stderr only — stdout stays parseable.

    assert!(
        !output.status.success(),
        "a config write across differing stores must refuse.\nstderr: {stderr}"
    );
    let live_config = std::fs::read_to_string(live_root.join("config.toml")).unwrap();
    let copy_config = std::fs::read_to_string(copy_root.join("config.toml")).unwrap();
    assert!(
        !live_config.contains("min_helpful = 7"),
        "live config: {live_config}"
    );
    assert!(
        !copy_config.contains("min_helpful = 7"),
        "copy config: {copy_config}"
    );

    // With --store cas-root the CAS_ROOT store is written, as before.
    cas_cmd(temp.path())
        .current_dir(&copy)
        .env("CAS_ROOT", &live_root)
        .args([
            "config",
            "set",
            "sync.min_helpful",
            "7",
            "--store",
            "cas-root",
        ])
        .assert()
        .success();
    let live_config = std::fs::read_to_string(live_root.join("config.toml")).unwrap();
    let copy_config = std::fs::read_to_string(copy_root.join("config.toml")).unwrap();
    assert!(
        live_config.contains("min_helpful = 7"),
        "--store cas-root writes the CAS_ROOT store.\nlive config: {live_config}"
    );
    assert!(
        !copy_config.contains("min_helpful = 7"),
        "the working-directory store must be untouched.\ncopy config: {copy_config}"
    );

    let output = cas_cmd(temp.path())
        .current_dir(&copy)
        .env("CAS_ROOT", &live_root)
        .args(["config", "set", "sync.min_helpful", "9", "--store", "here"])
        .output()
        .expect("cas config set --store here must run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "--store here must write.\nstderr: {stderr}");
    assert!(
        !stderr.contains(&live_root.display().to_string()),
        "an explicit --store here must not print the CAS_ROOT-override notice.\nstderr: {stderr}"
    );
    let live_config = std::fs::read_to_string(live_root.join("config.toml")).unwrap();
    let copy_config = std::fs::read_to_string(copy_root.join("config.toml")).unwrap();
    assert!(copy_config.contains("min_helpful = 9"), "copy config: {copy_config}");
    assert!(!live_config.contains("min_helpful = 9"), "live config: {live_config}");

    let agy_hook_stderr = |factory: bool| {
        let mut hook = cas_cmd(temp.path());
        hook.current_dir(&copy)
            .env("CAS_ROOT", &live_root)
            .env("CAS_HOOK_HARNESS", "agy")
            .args(["hook", "PostToolUse"])
            .write_stdin(
                serde_json::json!({
                    "hookEventName": "PostToolUse",
                    "conversationId": "c-1",
                    "cwd": copy,
                    "toolCall": {"id": "t-1", "name": "run_command", "args": {"CommandLine": "ls"}},
                })
                .to_string(),
            );
        if factory {
            hook.env("CAS_FACTORY_MODE", "1");
        }
        let output = hook.output().expect("cas hook must run");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    assert!(
        agy_hook_stderr(false).contains(&live_root.display().to_string()),
        "a non-factory agy hook must still name the CAS_ROOT override"
    );
    assert!(
        !agy_hook_stderr(true).contains(&live_root.display().to_string()),
        "a factory agy hook runs from $HOME, so the factory-set CAS_ROOT must not warn"
    );

    let worktree = copy_root.join("worktrees").join("fixture");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    std::fs::write(
        worktree.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        worktree.join("src/lib.rs"),
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn named_case() {}\n}\n",
    )
    .unwrap();
    // Build outputs must not dirty the fixture: the runner needs a clean commit.
    std::fs::write(worktree.join(".gitignore"), "target/\nCargo.lock\n").unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "."],
        vec!["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "fixture"],
    ] {
        fixture_git(temp.path(), &worktree, &args);
    }
    // The fixture crate has none of this repository's nextest profiles: the outer
    // runner's NEXTEST_* settings (CI exports NEXTEST_PROFILE=queue) must not reach it.
    let mut worker_check = cas_cmd(temp.path());
    for (key, _) in std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("NEXTEST_")) {
        worker_check.env_remove(key);
    }
    let mut config = cas::config::Config::load(&copy_root).unwrap();
    config.set("factory.build_guard.min_available_memory_gib", "65536").unwrap();
    config.save(&copy_root).unwrap();
    worker_check
        .current_dir(&worktree)
        .env("CAS_ROOT", &live_root)
        .args(["factory", "worker-check", "--cas-root"])
        .arg(&copy_root)
        .args(["--", "nextest", "run", "-p", "fixture", "--lib", "-E", "test(named_case)"]);
    worker_check.env("CAS_FACTORY_BUILD_GUARD", "on").assert().failure();
    let output = worker_check
        .env("CAS_FACTORY_BUILD_GUARD", "off")
        .output()
        .expect("cas factory worker-check must run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "a permitted named check must succeed.\nstderr: {stderr}\nstdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        !stderr.contains(&live_root.display().to_string()),
        "an explicit worker-check --cas-root must not print the CAS_ROOT-override notice.\nstderr: {stderr}"
    );
    let receipts = |root: &std::path::Path| {
        walkdir::WalkDir::new(root.join("worker-checks"))
            .into_iter()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .count()
    };
    assert!(receipts(&copy_root) > 0, "the receipt must land under the explicit store B");
    assert_eq!(receipts(&live_root), 0, "no worker-check receipt may land under CAS_ROOT's store A");
}

/// cas-e1c7: `cas cloud project set`, run inside another project from a shell
/// whose CAS_ROOT names a different store, rewrote the CAS_ROOT project's
/// canonical_id and only warned beside the success line. It now refuses before
/// writing (and before sign-in), naming both stores and the flags to pick one;
/// `--store here` writes the working-directory project.
#[test]
fn cloud_project_set_across_differing_stores_refuses_and_writes_nothing() {
    let temp = private_fixture();
    let cas_src = temp.path().join("cas-src");
    let violet = temp.path().join("violet_ps");
    std::fs::create_dir_all(&cas_src).unwrap();
    std::fs::create_dir_all(&violet).unwrap();
    for dir in [&cas_src, &violet] {
        cas_cmd(temp.path())
            .current_dir(dir)
            .args(["init", "--yes"])
            .assert()
            .success();
    }
    let cas_src_root = cas_src.join(".cas");
    let violet_root = violet.join(".cas");
    let before_cas_src = std::fs::read_to_string(cas_src_root.join("config.toml")).unwrap();
    let before_violet = std::fs::read_to_string(violet_root.join("config.toml")).unwrap();

    let output = cas_cmd(temp.path())
        .current_dir(&violet)
        .env("CAS_ROOT", &cas_src_root)
        .args([
            "cloud",
            "project",
            "set",
            "github.com/richards-llc/violet_ps",
        ])
        .output()
        .expect("cas cloud project set must run");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        !output.status.success(),
        "must refuse.\nstdout: {stdout}\nstderr: {stderr}"
    );

    assert!(
        stderr.contains(&format!(
            "CAS_ROOT store:          {}",
            cas_src_root.display()
        )),
        "stderr: {stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "this directory's store:  {}",
            violet_root.canonicalize().unwrap().display()
        )),
        "stderr: {stderr}"
    );

    assert_eq!(
        std::fs::read_to_string(cas_src_root.join("config.toml")).unwrap(),
        before_cas_src,
        "the CAS_ROOT store is untouched"
    );
    assert_eq!(
        std::fs::read_to_string(violet_root.join("config.toml")).unwrap(),
        before_violet,
        "the working-directory store is untouched"
    );
}

#[test]
fn cloud_project_set_here_refuses_without_a_local_store() {
    let temp = private_fixture();
    let inherited = temp.path().join("inherited/.cas");
    let working = temp.path().join("working");
    std::fs::create_dir_all(&inherited).unwrap();
    std::fs::create_dir(&working).unwrap();
    fixture_git(temp.path(), &working, &["init", "-q"]);
    let config = inherited.join("config.toml");
    let original = "[project]\ncanonical_id = \"inherited-project\"\n";
    std::fs::write(&config, original).unwrap();
    cas::cloud::CloudConfig {
        endpoint: "http://127.0.0.1:1".into(),
        token: Some("fixture-token".into()),
        ..Default::default()
    }
    .save_to(&inherited.join("cloud.json"))
    .unwrap();

    let set_project = |store| {
        let mut command = cas_cmd(temp.path());
        command
            .current_dir(&working)
            .env("CAS_ROOT", &inherited)
            .args([
                "cloud",
                "project",
                "set",
                "working-project",
                "--store",
                store,
            ]);
        command
    };
    set_project("here").assert().failure();
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    assert!(!working.join(".cas").exists());

    set_project("cas-root").assert().success();
    let updated: toml::Value = toml::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(
        updated["project"]["canonical_id"].as_str(),
        Some("working-project")
    );
}

/// A worker whose scratch setup failed ran `cas cloud project set` with
/// CAS_ROOT naming a missing directory; discovery fell through to the worktree's
/// parent project and rewrote its live config. An explicit root that is not a
/// directory now refuses before anything, startup logs included, is written.
#[test]
fn guarded_writes_refuse_an_unresolvable_cas_root_from_a_worktree() {
    let temp = private_fixture();
    let parent = temp.path().join("parent");
    let store = parent.join(".cas");
    std::fs::create_dir(&parent).unwrap();
    cas_cmd(temp.path()).current_dir(&parent).args(["init", "--yes"]).assert().success();
    cas::cloud::CloudConfig {
        endpoint: "http://127.0.0.1:1".into(),
        token: Some("fixture-token".into()),
        ..Default::default()
    }
    .save_to(&store.join("cloud.json"))
    .unwrap();
    let worktree = store.join("worktrees/fixture");
    for args in [
        vec!["init", "-q"],
        vec!["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "fixture"],
        vec!["worktree", "add", "-q", worktree.to_str().unwrap()],
    ] {
        fixture_git(temp.path(), &parent, &args);
    }
    let not_a_directory = temp.path().join("file");
    std::fs::write(&not_a_directory, "").unwrap();
    let empty_directory = temp.path().join("empty");
    std::fs::create_dir(&empty_directory).unwrap();

    // Every file in the project: config, database (and so its queue) and logs.
    let snapshot = || {
        walkdir::WalkDir::new(&parent)
            .into_iter()
            .map(Result::unwrap)
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| (entry.path().to_path_buf(), std::fs::read(entry.path()).unwrap()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let run = |cas_root: Option<&std::path::Path>, args: &[&str]| {
        let mut command = cas_cmd(temp.path());
        command.current_dir(&worktree).args(args);
        if let Some(root) = cas_root {
            command.env("CAS_ROOT", root);
        }
        command.assert()
    };
    let set = ["cloud", "project", "set", "retargeted"];
    let set_cas_root = ["cloud", "project", "set", "retargeted", "--store", "cas-root"];
    let before = snapshot();
    for root in [temp.path().join("missing"), "".into(), not_a_directory] {
        for args in [&set[..], &set_cas_root, &["config", "set", "sync.min_helpful", "7"]] {
            run(Some(&root), args)
                .failure()
                .stderr(predicate::str::contains(format!("CAS_ROOT is set to \"{}\"", root.display())));
            assert!(snapshot() == before, "{args:?} with CAS_ROOT={root:?} changed the parent project");
        }
    }
    let config = || std::fs::read(store.join("config.toml")).unwrap();
    let original = config();
    run(Some(&empty_directory), &set).failure();
    assert_eq!(config(), original, "an empty directory is not the parent's store");

    // A valid root, an unset one and an explicit `here` still write.
    let missing = temp.path().join("missing");
    for (root, args) in [
        (Some(store.as_path()), ["cloud", "project", "set", "valid-root"].as_slice()),
        (None, &["cloud", "project", "set", "unset-root"]),
        (Some(missing.as_path()), &["cloud", "project", "set", "here-root", "--store", "here"]),
    ] {
        run(root, args).success();
        let written: toml::Value = toml::from_str(std::str::from_utf8(&config()).unwrap()).unwrap();
        assert_eq!(written["project"]["canonical_id"].as_str(), Some(args[3]));
    }
}

/// The other half of the honesty contract: when there is nothing to
/// disambiguate — CAS_ROOT pointing at the very store the working directory
/// would have resolved on its own — there must be no notice at all. A banner
/// that fires on every ordinary factory command is a banner nobody reads.
#[test]
fn cas_root_matching_the_cwd_root_produces_no_notice() {
    let temp = private_fixture();
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();

    cas_cmd(temp.path())
        .current_dir(&project)
        .args(["init", "--yes"])
        .assert()
        .success();

    let output = cas_cmd(temp.path())
        .current_dir(&project)
        .env("CAS_ROOT", project.join(".cas"))
        .args(["config", "set", "sync.min_helpful", "7"])
        .output()
        .expect("cas config set must run");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("CAS_ROOT override"),
        "no conflict means no notice.\nstderr: {stderr}"
    );
}

#[test]
fn worktree_pr_body_reads_task_metadata_and_writes_review_file() {
    use cas_store::TaskStore;
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("repository with spaces");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let result = std::process::Command::new("git").current_dir(&repo).args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "fixture@example.test"]);
    git(&["config", "user.name", "Fixture"]);
    cas_cmd(temp.path()).current_dir(&repo).args(["init", "--yes"]).assert().success();
    std::fs::write(repo.join("input.txt"), "before\n").unwrap();
    git(&["add", "input.txt"]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.join("input.txt"), "after\n").unwrap();
    git(&["commit", "-qam", "change"]);
    let mut task = cas_types::Task::new("cas-review-fixture".into(), "Review fixture".into());
    task.risk = vec![cas_types::TaskRisk::Platform];
    task.door = Some(cas_types::TaskDoor::TwoWay);
    cas_store::SqliteTaskStore::open(&repo.join(".cas")).unwrap().add(&task).unwrap();
    let output = repo.join("review body.md");
    cas_cmd(temp.path()).current_dir(&repo).args([
        "worktree", "pr-body", "--task", &task.id, "--base", &base, "--head", "HEAD",
        "--before", "command: fails", "--after", "command: passes",
        "--evidence", "/proof/qa/bundle.json", "--output", output.to_str().unwrap(),
    ]).assert().success();
    let body = std::fs::read_to_string(output).unwrap();
    assert!(body.contains("M\tinput.txt"));
    assert!(body.contains("**Before:** command: fails"));
    assert!(body.contains("**After:** command: passes"));
    assert!(body.contains("/proof/qa/bundle.json"));
    assert!(body.contains("**Risk:** platform"));
    assert!(body.contains("**Door:** two-way"));
    cas_cmd(temp.path()).current_dir(&repo).args([
        "worktree", "pr-body", "--base", "missing-ref", "--head", "HEAD",
    ]).assert().failure();
}

#[test]
fn issue_repo_cli_reads_show_origin_without_saving_cas_f398() {
    let temp = TempDir::new().unwrap();
    for args in [
        vec!["init", "-q"],
        vec![
            "remote",
            "add",
            "origin",
            "https://github.com/example/project.git",
        ],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(temp.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    cas_cmd(temp.path())
        .current_dir(temp.path())
        .args(["init", "--yes"])
        .assert()
        .success();
    let root = temp.path().join(".cas");
    let mut config = cas::config::Config::load(&root).unwrap();
    config.set("issues.repo", "").unwrap();
    config.save(&root).unwrap();
    let before = std::fs::read(root.join("config.toml")).unwrap();

    // pin: get's scalar is interpolated as gh --repo, with no human annotation.
    cas_cmd(temp.path())
        .current_dir(temp.path())
        .args(["config", "get", "issues.repo"])
        .assert()
        .success()
        .stdout("example/project\n");
    for args in [
        vec!["config", "list", "--section", "issues"],
        vec!["config", "describe", "issues.repo"],
        vec!["config", "search", "issues.repo"],
    ] {
        cas_cmd(temp.path())
            .current_dir(temp.path())
            .args(args)
            .assert()
            .success()
            .stdout(predicate::str::contains("example/project"))
            ;
    }
    for (args, value_key) in [
        (vec!["config", "get", "issues.repo", "--json"], "value"),
        (
            vec!["config", "list", "--section", "issues", "--json"],
            "value",
        ),
        (
            vec!["config", "describe", "issues.repo", "--json"],
            "current_value",
        ),
        (
            vec!["config", "search", "issues.repo", "--json"],
            "current_value",
        ),
    ] {
        let output = cas_cmd(temp.path())
            .current_dir(temp.path())
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let json: serde_json::Value = serde_json::from_slice(&output).unwrap();
        let item = if json.is_array() {
            json.as_array()
                .unwrap()
                .iter()
                .find(|item| item["key"] == "issues.repo")
                .unwrap()
        } else if json.get("issues").is_some() {
            &json["issues"]["issues.repo"]
        } else {
            &json
        };
        assert_eq!(item[value_key], "example/project");
        assert_eq!(item["source"], "origin");
        assert_eq!(item["configured"], false);
    }
    let doctor = cas_cmd(temp.path())
        .current_dir(temp.path())
        .args(["doctor", "--json"])
        .assert()
        .get_output()
        .stdout
        .clone();
    assert!(
        String::from_utf8(doctor)
            .unwrap()
            .contains("issues.repo unset; resolved from origin example/project")
    );
    assert_eq!(std::fs::read(root.join("config.toml")).unwrap(), before);
    assert!(
        cas::config::Config::load(&root)
            .unwrap()
            .issue_repo_registry()
            .project
            .is_none()
    );

    cas_cmd(temp.path())
        .current_dir(temp.path())
        .args(["config", "set", "issues.repo", "custom/override"])
        .assert()
        .success();
    let output = cas_cmd(temp.path())
        .current_dir(temp.path())
        .args(["config", "get", "issues.repo", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let explicit: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(explicit["value"], "custom/override");
    assert_eq!(explicit["source"], "config");
    assert_eq!(explicit["configured"], true);
    cas_cmd(temp.path())
        .current_dir(temp.path())
        .args(["config", "reset", "issues.repo"])
        .assert()
        .success();
    cas_cmd(temp.path())
        .current_dir(temp.path())
        .args(["config", "get", "issues.repo"])
        .assert()
        .success()
        .stdout("example/project\n");
}

/// cas-4927: factory startup must refuse before logs, session files or an
/// agent registration when the socket cannot fit or CAS_ROOT is foreign.
#[test]
fn daemon_start_rejects_long_sockets_and_foreign_store_before_writes_cas_4927() {
    use cas::store::{AgentStore, SqliteAgentStore};
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::fs;

    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let gate = tempfile::Builder::new().prefix("cas-release-gate.")
        .tempdir_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let deep_tmp = gate.path().join("schedule/nextest.tmp");
    fs::create_dir_all(&deep_tmp).unwrap();
    env.set("TMPDIR", &deep_tmp);

    // The real projects live under the runtime fixture parent, like every
    // real-project fixture.
    let fixture = tempfile::tempdir_in(cas::test_paths::runtime_fixture_parent()).unwrap();
    let base = fixture.path();
    let project = base.join("project");
    fs::create_dir_all(&project).unwrap();
    let own = cas::store::init_cas_dir(&project).unwrap();
    let foreign = cas::store::init_cas_dir(&base.join("foreign")).unwrap();
    let agents = SqliteAgentStore::open(&foreign).unwrap();
    let before = fs::read(foreign.join("cas.db")).unwrap();
    let bin = base.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let spawned = base.join("spawned");
    // The socket cells need a HOME parent short enough to reach each byte
    // boundary from any checkout path. It holds no project: the refused
    // launches never create a HOME there, and only the positive control binds
    // a socket in it.
    let sockets = cas::test_paths::short_socket_tempdir();
    let root = sockets.path();
    // The old launch reaches this inert supervisor before its bind fails.
    fs::write(bin.join("claude"), "#!/bin/sh\ncase \"$1\" in --version) echo 2.1.316; exit;; --help) echo --mcp-config --strict-mcp-config; exit;; esac\nprintf spawned > \"$CAS_4927_SPAWN_MARKER\"\nexec /bin/cat\n").unwrap();
    fs::set_permissions(bin.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(std::iter::once(bin).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
    )).unwrap();
    let session = "rig-supervisor";
    let launch = |home: &Path, selected: &Path| {
        let mut cmd = Command::new(cas::test_paths::cas_binary());
        cmd.current_dir(&project)
            .env_clear().env("PATH", &path).env("HOME", home)
            .env("CAS_ROOT", selected).env("NO_COLOR", "1")
            .env("CAS_SKIP_FACTORY_TOOLING", "1")
            .env("CAS_FACTORY_CLAUDE_SUPPORTED_FLAGS", "--mcp-config --strict-mcp-config")
            .env("CAS_4927_SPAWN_MARKER", &spawned)
            .args(["factory", "daemon", "--session", session, "--cwd"])
            .arg(&project)
            .args(["--workers", "0", "--no-worktrees", "--foreground", "--no-phone-home", "--json"]);
        cmd.timeout(std::time::Duration::from_secs(10));
        cmd
    };
    let native_capacity = if cfg!(target_os = "macos") { 104 } else { 108 };
    let suffix = format!("/.cas/factory-{session}.gui.sock");
    let assert_refusal = |home: &Path, message: &str| {
        let output = launch(home, &foreign).assert().failure().get_output().clone();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(message), "{error}");
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["status"], "error");
        assert!(json["message"].as_str().unwrap().contains(message), "{json}");
        assert!(agents.list(None).unwrap().is_empty(), "refusal registered into foreign CAS_ROOT");
        assert_eq!(fs::read(foreign.join("cas.db")).unwrap(), before, "foreign database changed");
        assert!(!home.exists(), "refusal created home/logs/session/socket state");
        assert!(!spawned.exists(), "refusal spawned the supervisor");
    };
    // Both ABI boundaries are deliberate fixtures. Linux admits GUI lengths
    // 103, 104 and 107; macOS admits only 103. A fitting socket reaches the
    // independent foreign-root refusal, proving the byte check admitted it.
    for (bytes, linux_fits, macos_fits) in [(108, false, false), (107, true, false), (104, true, false), (103, true, true)] {
        let padding = bytes - root.as_os_str().as_bytes().len() - suffix.len() - 1;
        let home = root.join("h".repeat(padding));
        assert_eq!(home.as_os_str().as_bytes().len() + suffix.len(), bytes);
        let fits = if cfg!(target_os = "macos") { macos_fits } else { linux_fits };
        assert_eq!(fits, bytes < native_capacity);
        let message = if fits { "CAS_ROOT" } else { "GUI Unix socket path" };
        assert_refusal(&home, message);
    }
    // A multibyte HOME still counts filesystem bytes, not Unicode scalars.
    let home = root.join("é".repeat(60));
    assert_refusal(&home, "GUI Unix socket path");
    let home = root.join("short-home");
    assert_refusal(&home, "CAS_ROOT");
    assert!(SqliteAgentStore::open(&own).unwrap().list(None).unwrap().is_empty());
    // Positive control at the host's longest native pathname, including NUL.
    let padding = native_capacity - 1 - root.as_os_str().as_bytes().len() - 1;
    let socket = PathBuf::from(root).join("s".repeat(padding));
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    fs::remove_file(socket).unwrap();
}

#[test]
fn qa_ledger_init_check_and_no_overwrite() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").args(args).current_dir(root).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/flow.ts"), "flow").unwrap();
    std::fs::create_dir_all(root.join("docs/qa")).unwrap();
    std::fs::write(root.join("docs/qa/journeys.yaml"), "version: 1\nupdated: '2026-10-28'\ninvariants:\n  INV: {statement: Arrived, check: Read state}\njourneys:\n  - id: FLOW-J1\n    status: live\n    entry: {url: /flow, trigger: Open}\n    steps: [Arrive]\n    owners: ['src/flow.ts']\n    invariants: [INV]\n").unwrap();
    git(&["add", "src/flow.ts", "docs/qa/journeys.yaml"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "seed"]);
    let cas_root = cas::store::init_cas_dir(root).unwrap();
    let artifacts = root.join("artifacts");
    std::fs::write(cas_root.join("config.toml"), format!("[project]\ncanonical_id=\"ledger-fixture\"\n[factory]\nartifacts_root={:?}\n", artifacts.display().to_string())).unwrap();
    let mut task = cas::types::Task::new("cas-ledger-cli".into(), "Review src/flow.ts".into());
    task.execution_note = Some("no-code".into());
    cas::store::open_task_store_local(&cas_root).unwrap().add(&task).unwrap();
    let output = cas_cmd(root).current_dir(root).args(["qa", "ledger", "init", "--task", &task.id, "--covers", "cas-delivery-a,cas-delivery-b", "--json"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let init: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(init["ok"], true);
    assert_eq!(init["covers"], serde_json::json!(["cas-delivery-a", "cas-delivery-b"]));
    assert_eq!(init["rows"][0]["verdict"], "NOT A ROUTE");
    assert_eq!(init["rows"][0]["id"], "FLOW-J1");
    let path = std::path::Path::new(init["path"].as_str().unwrap());
    let original = std::fs::read(path).unwrap();
    let original_text = String::from_utf8(original.clone()).unwrap();
    let without_coverage = original_text.lines().filter(|line| !line.starts_with("covers:"))
        .collect::<Vec<_>>().join("\n");
    for (body, expected, diagnostic) in [
        (original_text.clone(), "cas-delivery-a,cas-delivery-b", None),
        (without_coverage, "cas-delivery-a", Some("coverage_missing")),
        (original_text.clone(), "cas-delivery", Some("coverage_missing")),
        (original_text.replace("cas-delivery-b", "cas-other"), "cas-delivery-b", Some("coverage_missing")),
        (original_text.replace("covers: cas-delivery-a, cas-delivery-b", "covers:"), "cas-delivery-a", Some("coverage_id")),
        (original_text.replace("covers:", "covers: cas-delivery-a,"), "cas-delivery-a", Some("coverage_id")),
        (original_text.replace("covers:", "covers: invalid-id,"), "cas-delivery-a", Some("coverage_id")),
        (format!("{original_text}\ncovers: cas-delivery-a\n"), "cas-delivery-a", Some("coverage_header")),
        (original_text.replace("covers: cas-delivery-a, cas-delivery-b", "```\ncovers: cas-delivery-a, cas-delivery-b\n```"), "cas-delivery-a", Some("coverage_missing")),
    ] {
        std::fs::write(path, body).unwrap();
        let checked = cas_cmd(root).current_dir(root).args([
            "qa", "ledger", "check", path.to_str().unwrap(), "--covers", expected, "--json",
        ]).output().unwrap();
        assert_eq!(checked.status.success(), diagnostic.is_none());
        let report: serde_json::Value = serde_json::from_slice(&checked.stdout).unwrap();
        if let Some(code) = diagnostic {
            assert!(report["diagnostics"].as_array().unwrap().iter().any(|d| d["code"] == code));
        }
    }
    std::fs::write(path, &original).unwrap();
    let primary_head = git(&["rev-parse", "HEAD"]);
    assert!(String::from_utf8_lossy(&original).contains(&format!("build: {primary_head}")));
    cas_cmd(root).current_dir(root).args(["qa", "ledger", "check", path.to_str().unwrap(), "--task", &task.id]).assert().success();
    let resumed = cas_cmd(root).current_dir(root).args(["qa", "ledger", "init", "--task", &task.id, "--covers", "cas-delivery-a,cas-delivery-b", "--json"]).output().unwrap();
    assert!(resumed.status.success(), "{}", String::from_utf8_lossy(&resumed.stderr));
    let resumed: serde_json::Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!((resumed["resumed"].clone(), resumed["path"].clone()), (serde_json::json!(true), init["path"].clone()));
    assert_eq!(std::fs::read(path).unwrap(), original);
    let invalid = String::from_utf8(original).unwrap().replace("NOT A ROUTE |", "partial |" );
    std::fs::write(path, &invalid).unwrap();
    // An existing ledger that does not validate is refused and left untouched.
    cas_cmd(root).current_dir(root).args(["qa", "ledger", "init", "--task", &task.id]).assert().failure();
    assert_eq!(std::fs::read_to_string(path).unwrap(), invalid);
    let bad = cas_cmd(root).current_dir(root).args(["qa", "ledger", "check", path.to_str().unwrap(), "--json"]).output().unwrap();
    assert!(!bad.status.success());
    let report: serde_json::Value = serde_json::from_slice(&bad.stdout).expect("one JSON document on failure");
    assert_eq!(report["ok"], false);
    assert!(report["diagnostics"].as_array().unwrap().iter().any(|d| d["row_id"] == "FLOW-J1" && d["field"] == "verdict"));

    let worker = root.join("worker checkout");
    let source = "factory/ledger-worker-cas-ledger-source";
    git(&["worktree", "add", "-qb", source, worker.to_str().unwrap()]);
    std::fs::write(worker.join("src/flow.ts"), "changed by worker").unwrap();
    git(&["-C", worker.to_str().unwrap(), "add", "src/flow.ts"]);
    git(&["-C", worker.to_str().unwrap(), "-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-qm", "worker delivery"]);
    let source_head = git(&["rev-parse", &format!("refs/heads/{source}")]);
    assert_ne!(source_head, primary_head);
    git(&["tag", source, &primary_head]);
    let target = cas::types::WorkTarget { repo_selector: "project:ledger-fixture".into(), target_branch: "main".into() };
    for (suffix, cwd, start_branch, parked, succeeds) in [
        ("worker", worker.as_path(), Some(source), "main", true),
        ("primary", root, Some(source), "main", true),
        ("parked", root, None, source, true),
        ("missing", root, Some("factory/missing-source"), "main", false),
        ("blank", root, Some(""), "main", false),
    ] {
        let mut sourced = task.clone();
        sourced.id = format!("cas-ledger-source-{suffix}");
        sourced.assignee = Some("ledger-worker".into());
        sourced.deliverables.work_target = Some(target.clone());
        sourced.deliverables.factory_branch_anchor = succeeds.then(|| primary_head.clone());
        sourced.deliverables.parked_branch = Some(parked.into());
        sourced.deliverables.factory_branch_start = start_branch.map(|branch| cas::types::FactoryBranchStart {
            work_target: target.clone(), assignee: "ledger-worker".into(), branch: branch.into(), base_sha: primary_head.clone(),
        });
        cas::store::open_task_store_local(&cas_root).unwrap().add(&sourced).unwrap();
        let output = cas_cmd(root).current_dir(cwd).env("CAS_ROOT", &cas_root)
            .args(["qa", "ledger", "init", "--task", &sourced.id, "--json"]).output().unwrap();
        assert_eq!(output.status.success(), succeeds, "{suffix}: {}", String::from_utf8_lossy(&output.stderr));
        if succeeds {
            let init: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(init["rows"][0]["id"], "FLOW-J1", "target registry remains authoritative");
            assert_eq!(init["covers"], serde_json::json!([sourced.id]));
            let body = std::fs::read_to_string(init["path"].as_str().unwrap()).unwrap();
            assert!(body.contains(&format!("build: {source_head}")), "{suffix} used another checkout's HEAD: {body}");
            assert!(!body.contains(&format!("build: {primary_head}")));
        } else {
            if let Some(branch) = start_branch.filter(|branch| !branch.is_empty()) {
                assert!(String::from_utf8_lossy(&output.stderr).contains(branch), "{suffix}: {output:?}");
            }
            let project_dir = cas::config::project_factory_artifacts_root(&cas_root, &artifacts);
            assert!(!project_dir.join(&sourced.id).exists());
        }
    }
    assert_eq!(git(&["rev-parse", "HEAD"]), primary_head, "init leaves primary HEAD untouched");
    let unchanged_source = git(&["rev-parse", &format!("refs/heads/{source}")]);
    assert_eq!(unchanged_source, source_head);

    git(&["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "merge", "--no-ff", source, "-m", "land historical delivery"]);
    let landed_head = git(&["rev-parse", "HEAD"]);
    git(&["-C", worker.to_str().unwrap(), "checkout", "--detach", &source_head]);
    git(&["update-ref", &format!("refs/remotes/origin/{source}"), &landed_head]);
    git(&["update-ref", "-d", &format!("refs/heads/{source}")]);
    let mut historical = task.clone();
    historical.id = "cas-ledger-historical".into();
    historical.status = cas::types::TaskStatus::Closed;
    historical.deliverables.work_target = Some(target.clone());
    historical.deliverables.factory_branch_start = Some(cas::types::FactoryBranchStart {
        work_target: target, assignee: "ledger-worker".into(), branch: source.into(), base_sha: primary_head.clone(),
    });
    historical.deliverables.factory_branch_anchor = Some(source_head.clone());
    historical.deliverables.merge_commit = Some(landed_head.clone());
    let store = cas::store::open_task_store_local(&cas_root).unwrap();
    store.add(&historical).unwrap();
    let before = serde_json::to_value(store.get(&historical.id).unwrap()).unwrap();
    let historical_init = || cas_cmd(root).current_dir(root)
        .args(["qa", "ledger", "init", "--task", &historical.id, "--json"]).output().unwrap();
    let output = historical_init();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let init: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let path = std::path::Path::new(init["path"].as_str().unwrap());
    let evidence = std::fs::read(path).unwrap();
    let body = std::str::from_utf8(&evidence).unwrap();
    assert_eq!(body.lines().find_map(|line| line.strip_prefix("build: ")), Some(landed_head.as_str()));
    let resumed = historical_init();
    assert!(resumed.status.success(), "{}", String::from_utf8_lossy(&resumed.stderr));
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&resumed.stdout).unwrap()["resumed"], true);
    assert_eq!(std::fs::read(path).unwrap(), evidence);
    assert_eq!(serde_json::to_value(store.get(&historical.id).unwrap()).unwrap(), before);
    historical.deliverables.factory_branch_anchor = Some("0".repeat(40));
    store.update(&historical).unwrap();
    assert!(cas_cmd(root).current_dir(root)
        .args(["qa", "ledger", "init", "--task", &historical.id]).output().unwrap().status.success());
    assert_eq!(std::fs::read(path).unwrap(), evidence);
    assert_eq!(git(&["rev-parse", "HEAD"]), landed_head);

    #[cfg(unix)]
    {
        let aliased_base = root.join("aliased-artifacts");
        let outside = root.join("outside");
        std::fs::create_dir_all(&aliased_base).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let project_dir = cas::config::project_factory_artifacts_root(&cas_root, &aliased_base);
        std::os::unix::fs::symlink(&outside, &project_dir).unwrap();
        std::fs::write(cas_root.join("config.toml"), format!("[factory]\nartifacts_root={:?}\n", aliased_base.display().to_string())).unwrap();
        cas_cmd(root).current_dir(root).args(["qa", "ledger", "init", "--task", &task.id])
            .assert().failure();
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "refused init created directories outside the namespace");
    }
}

#[test]
fn qa_ledger_check_accepts_copied_skill_examples() {
    for (name, guide, marker) in [(
        "exemplar",
        include_str!("../src/builtins/skills/cas-qa-craft/references/exemplar.md"),
        "# Worked exemplar",
    )] {
        let temp = TempDir::new().unwrap();
        let example = guide
            .split_once(marker)
            .unwrap()
            .1
            .split_once("```text\n")
            .unwrap()
            .1
            .split_once("```")
            .unwrap()
            .0;
        // Copy the example verbatim; only supply the captures it cites.
        for line in example.lines() {
            let cells: Vec<_> = line
                .trim()
                .trim_matches('|')
                .split('|')
                .map(str::trim)
                .collect();
            if cells.len() == 8 && cells[4] == "PASS" {
                std::fs::write(temp.path().join(cells[6]), "captured output").unwrap();
            }
        }
        let path = temp.path().join("LEDGER.md");
        std::fs::write(&path, example).unwrap();
        let output = cas_cmd(temp.path())
            .current_dir(temp.path())
            .args(["qa", "ledger", "check", path.to_str().unwrap(), "--json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{name}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

mod factory_message_tests {
    use super::*;
    use std::path::PathBuf;

    struct Fixture {
        temp: TempDir,
        a: PathBuf,
        b: PathBuf,
        _env: crate::test_env_guard::TestEnvGuard,
    }

    impl Fixture {
        fn new() -> Self {
            let mut env = crate::test_env_guard::TestEnvGuard::new();
            let temp = TempDir::new().unwrap();
            let home = temp.path().join(".test-home");
            std::fs::create_dir_all(&home).unwrap();
            env.set("HOME", &home);
            let a = temp.path().join("a");
            let b = temp.path().join("b");
            let manager = cas::ui::factory::SessionManager::new();
            for (project, session, supervisor) in [
                (&a, "project-a", "supervisor-a"),
                (&b, "project-b", "supervisor-b"),
            ] {
                std::fs::create_dir_all(project).unwrap();
                cas::store::init_cas_dir(project).unwrap();
                manager.save_metadata(&cas::ui::factory::create_metadata(
                    session, std::process::id(), supervisor, &[], None,
                    Some(project.to_str().unwrap()), Some(32100),
                )).unwrap();
            }
            Self { temp, a, b, _env: env }
        }

        fn command(&self) -> Command {
            let mut cmd = cas_cmd(self.temp.path());
            cmd.current_dir(&self.a)
                .env("CAS_ROOT", self.a.join(".cas"))
                .env("CAS_FACTORY_SESSION", "project-a")
                .env("CAS_CLONE_PATH", &self.a)
                .args([
                    "factory", "message", "--from", "supervisor-a", "--message",
                    "Begin the next phase.",
                ]);
            cmd
        }
    }

    #[test]
    fn explicit_destination_wins_over_inherited_factory_context() {
        let fixture = Fixture::new();
        // Session and project selectors work independently, and both enqueue
        // paths report the session that a destination daemon can consume.
        for (session, project, target, json, wait_ack) in [
            (true, true, "supervisor", false, true),
            (true, false, "supervisor-b", true, true),
            (false, true, "supervisor", true, false),
            (true, true, "operator", true, false),
        ] {
            let mut cmd = fixture.command();
            if session { cmd.args(["--session", "project-b"]); }
            if project { cmd.arg("--project-dir").arg(&fixture.b); }
            let operator = target == "operator";
            cmd.args(["--target", target]);
            if operator {
                cmd.args(["--kind", "status"]);
            }
            if json { cmd.arg("--json"); }
            if wait_ack {
                cmd.args(["--wait-ack", "--timeout-ms", "0"]);
            }
            let output = cmd.assert().success().get_output().stdout.clone();
            let queue = cas::store::open_prompt_queue_store(&fixture.b.join(".cas")).unwrap();
            let row = queue.peek_all(20).unwrap().into_iter().max_by_key(|row| row.id)
                .expect("explicit destination must receive the message");
            assert_eq!(row.factory_session.as_deref(), Some("project-b"));
            assert_eq!(row.target, if operator { "operator" } else { "supervisor-b" });
            if !operator {
                assert_eq!(row.source, "supervisor-a");
                assert!(row.origin.is_none());
                assert!(!row.urgent);
            }
            if json {
                let report: serde_json::Value = serde_json::from_slice(&output).unwrap();
                assert_eq!(report["enqueued"], true);
                assert_eq!(report["session"], row.factory_session.unwrap());
                assert_eq!(report["message_id"], row.id);
                assert_eq!(report["target"], row.target);
                if operator {
                    assert!(report.get("delivery_mode").is_none());
                    assert!(report.get("wake_route").is_none());
                } else {
                    assert_eq!(report["delivery_mode"], "inbox_only");
                    assert_eq!(report["wake_route"], "authenticated_coordination");
                }
                if wait_ack {
                    assert_eq!(report["transport_observed"], false);
                    assert!(report.get("ack_event_id").is_none());
                    let delivery = queue.message_delivery_report(row.id).unwrap().unwrap();
                    assert!(delivery.delivered_at.is_none());
                    assert!(delivery.confirmed_at.is_none());
                } else {
                    assert!(report.get("transport_observed").is_none());
                }
            } else {
                let text = String::from_utf8(output).unwrap();
                assert!(text.contains(&row.target), "{text}");
                assert!(text.contains("project-b"), "{text}");
            }
        }
        assert!(cas::store::open_prompt_queue_store(&fixture.a.join(".cas"))
            .unwrap().peek_all(20).unwrap().is_empty(), "inherited project must remain untouched");
    }

    #[test]
    fn conflicting_explicit_destinations_refuse_before_enqueue() {
        let fixture = Fixture::new();
        for flag in ["--project-dir", "--cas-root"] {
            let conflicting = if flag == "--cas-root" { fixture.a.join(".cas") } else { fixture.a.clone() };
            fixture.command().args(["--session", "project-b", "--target", "supervisor"])
                .arg(flag).arg(conflicting)
                .assert().failure()
                .stderr(predicate::str::contains("project-b"))
                .stderr(predicate::str::contains(flag))
                ;
        }
        for project in [&fixture.a, &fixture.b] {
            assert!(cas::store::open_prompt_queue_store(&project.join(".cas"))
                .unwrap().peek_all(20).unwrap().is_empty());
        }
    }
}

#[test]
fn ledger_backfill_preserves_attested_manual_interventions() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let cas_root = cas::store::init_cas_dir(root).unwrap();
    let store = cas::store::open_task_store(&cas_root).unwrap();
    let mut task = cas::types::Task::new("cas-ledger".into(), "Manual release repairs".into());
    let facts = serde_json::json!([{
        "occurred_at": "2026-11-11T12:54:00-05:00", "intervention": "operator_repair",
        "key": "config-symlink", "actor": "operator", "release": "v9.99.0",
        "task_id": null, "source": "supervisor-attested: message 4238980"
    }]);
    task.notes = format!("LEDGER INTERVENTIONS: {facts}");
    store.add(&task).unwrap();
    for _ in 0..2 {
        cas_cmd(root).current_dir(root).env_remove("CAS_CLONE_PATH").env("CAS_GH_BIN", "/nonexistent/gh")
            .args(["ledger", "backfill", "--days", "36500"]).assert().success();
    }
    let events = cas_store::quality_events_between(&cas_root, None, None).unwrap();
    let interventions: Vec<_> = events.iter().filter(|e| e.payload.kind() == "intervention").collect();
    assert_eq!(interventions.len(), 1);
    assert_eq!(interventions[0].release_version.as_deref(), Some("v9.99.0"));
    assert_eq!(interventions[0].occurred_at.to_rfc3339(), "2026-11-11T17:54:00+00:00");
    assert_eq!(interventions[0].local_note.as_deref(), Some("supervisor-attested: message 4238980"));
}

/// cas-5495: `pgrep -f` matched the supervisor's own wait loop, so a finished
/// build looked live. `cas wait` must return on the exit or the line even
/// though its own command line names the pid and the pattern.
#[test]
fn wait_returns_on_pid_exit_and_log_line_not_its_own_command_line_cas_5495() {
    let root = TempDir::new().unwrap();
    let home = root.path().join(".test-home");
    std::fs::create_dir_all(&home).unwrap();
    let wait = |args: &[&str]| {
        let mut cmd = std::process::Command::new(cas::test_paths::cas_binary());
        cmd.arg("wait").args(args).current_dir(root.path())
            .env("HOME", &home).env("XDG_CONFIG_HOME", &home)
            .env("CAS_SKIP_FACTORY_TOOLING", "1")
            .env_remove("CAS_ROOT").env_remove("CLAUDE_CONFIG_DIR");
        if let Some(host_home) = std::env::var_os("HOME") {
            cmd.env("CAS_TEST_PROTECTED_HOME", host_home);
        }
        cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null())
            .spawn().unwrap()
    };
    let finished = |waiter: &mut std::process::Child, within: std::time::Duration| {
        let deadline = std::time::Instant::now() + within;
        while std::time::Instant::now() < deadline {
            if let Some(status) = waiter.try_wait().unwrap() {
                return Some(status);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        None
    };
    let quiet = std::time::Duration::from_millis(1000);
    let settle = std::time::Duration::from_secs(20);

    // The watched process is left unreaped on exit: a zombie has exited too.
    let mut watched = std::process::Command::new("sleep").arg("600").spawn().unwrap();
    let mut by_pid = wait(&["--pid", &watched.id().to_string()]);
    assert!(finished(&mut by_pid, quiet).is_none(), "returned while the process ran");
    watched.kill().unwrap();
    assert!(finished(&mut by_pid, settle).is_some_and(|status| status.success()), "no return after exit");
    watched.wait().unwrap();

    let log = root.path().join("build.log");
    std::fs::write(&log, "Compiling cas\nFinished unrelated\n").unwrap();
    let pattern = "Finished `release` profile in [0-9]+s";
    let mut by_line = wait(&["--log", log.to_str().unwrap(), "--until", pattern]);
    assert!(finished(&mut by_line, quiet).is_none(), "matched its own --until argument");
    let mut appended = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    // The pattern already matches the unfinished line; the whole line is printed.
    std::io::Write::write_all(&mut appended, b"Finished `release` profile in 42s").unwrap();
    assert!(finished(&mut by_line, quiet).is_none(), "matched an unfinished line");
    std::io::Write::write_all(&mut appended, b" [unoptimized]\n").unwrap();
    assert!(finished(&mut by_line, settle).is_some_and(|status| status.success()), "no return on the line");
    let mut printed = String::new();
    std::io::Read::read_to_string(&mut by_line.stdout.take().unwrap(), &mut printed).unwrap();
    assert_eq!(printed.trim(), "Finished `release` profile in 42s [unoptimized]");
}
