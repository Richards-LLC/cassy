//! Hook tests from `crates/cas-hooks/src/handlers/handlers_middle/post_tool.rs` that need the `cas` application.

use serde_json::json;

use crate::hooks::{HookInput, handle_post_tool_use};
use crate::test_env_guard::TestEnvGuard;
use crate::hooks::HookOutput;
use crate::hooks::handlers::handlers_middle::{handle_post_tool_use_with_test_guardrail, post_tool_context};
use std::cell::Cell;

#[test]
fn supervisor_post_tool_use_resets_factory_progress_clock() {
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_FACTORY_SESSION", "post-tool-supervisor");
    env.set("CAS_AGENT_NAME", "supervisor");

    super::fixtures::write_session_metadata(
        "post-tool-supervisor",
        std::process::id(),
        None,
        Some("/tmp/project"),
    )
    .unwrap();

    let input = HookInput {
        session_id: "post-tool-supervisor-session".to_string(),
        cwd: "/tmp/project".to_string(),
        hook_event_name: "PostToolUse".to_string(),
        tool_name: Some("Read".to_string()),
        tool_input: Some(json!({ "file_path": "src/lib.rs" })),
        ..Default::default()
    };
    handle_post_tool_use(&input, Some(&env.home().join(".cas"))).unwrap();

    assert!(
        super::fixtures::session_has_supervisor_mcp_call("post-tool-supervisor").unwrap(),
        "a supervisor Read PostToolUse event must refresh factory progress"
    );
}

fn write_input() -> HookInput {
    HookInput {
        session_id: "post-tool-test".to_string(),
        cwd: "/tmp".to_string(),
        hook_event_name: "PostToolUse".to_string(),
        tool_name: Some("Write".to_string()),
        tool_input: Some(json!({
            "file_path": "/tmp/out.bin",
            "content": "large content"
        })),
        ..Default::default()
    }
}

fn context(output: &HookOutput) -> String {
    post_tool_context(output).unwrap_or_default().to_string()
}

fn warning_output() -> HookOutput {
    HookOutput::with_post_tool_context("TMPFS WARNING".to_string())
}

#[test]
fn post_tool_guardrail_warning_survives_capture_allowlist_skip() {
    let _env = super::fixtures::home_env();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("config.toml"),
        "[hooks]\ncapture_tools = [\"Bash\"]\n",
    )
    .unwrap();

    let output = handle_post_tool_use_with_test_guardrail(
        &write_input(),
        Some(tmp.path()),
        |_cas_root, _input| Some(warning_output()),
    )
    .unwrap();

    assert_eq!(context(&output), "TMPFS WARNING");
}

#[test]
fn post_tool_guardrail_warning_returns_after_normal_bash_side_effects() {
    let _env = super::fixtures::home_env();
    let tmp = tempfile::tempdir().unwrap();
    let input = HookInput {
        session_id: "post-tool-test".to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        hook_event_name: "PostToolUse".to_string(),
        tool_name: Some("Bash".to_string()),
        tool_input: Some(json!({ "command": "dd if=/dev/zero of=/tmp/blob" })),
        tool_response: Some(json!({"stdout": "", "stderr": "", "interrupted": false, "isImage": false, "noOutputExpected": false})),
        ..Default::default()
    };

    let output = handle_post_tool_use_with_test_guardrail(
        &input,
        Some(tmp.path()),
        |_cas_root, _input| Some(warning_output()),
    )
    .unwrap();

    assert_eq!(context(&output), "TMPFS WARNING");
}

#[test]
fn post_tool_guardrail_warning_survives_capture_disabled() {
    let _env = super::fixtures::home_env();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("config.toml"),
        "[hooks]\ncapture_enabled = false\n",
    )
    .unwrap();

    let output = handle_post_tool_use_with_test_guardrail(
        &write_input(),
        Some(tmp.path()),
        |_cas_root, _input| Some(warning_output()),
    )
    .unwrap();

    assert_eq!(context(&output), "TMPFS WARNING");
}

#[test]
fn post_tool_does_not_run_guardrail_for_read_hot_path() {
    let _env = super::fixtures::home_env();
    let tmp = tempfile::tempdir().unwrap();
    let called = Cell::new(false);
    let input = HookInput {
        session_id: "post-tool-test".to_string(),
        cwd: tmp.path().to_string_lossy().to_string(),
        hook_event_name: "PostToolUse".to_string(),
        tool_name: Some("Read".to_string()),
        tool_input: Some(json!({ "file_path": "src/lib.rs" })),
        ..Default::default()
    };

    let output = handle_post_tool_use_with_test_guardrail(
        &input,
        Some(tmp.path()),
        |_cas_root, _input| {
            called.set(true);
            Some(warning_output())
        },
    )
    .unwrap();

    assert!(!called.get(), "Read must not enter tmpfs guardrail");
    assert!(post_tool_context(&output).is_none());
    assert!(
        !tmp.path().join("tmpfs_guardrail").exists(),
        "Read hot path must not touch guardrail state"
    );
}

#[test]
fn post_tool_captures_claude_agy_codex_skill_reads_and_rejects_non_reads_and_failures() {
    let mut env = TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();

    // Create verified skill files on disk (one builtin-managed, one project skill with DMI).
    let wt_dir = project.path().join(".claude/skills/cas-writing-tests");
    let wt_refs = wt_dir.join("references");
    std::fs::create_dir_all(&wt_refs).unwrap();
    std::fs::write(
        wt_dir.join("SKILL.md"),
        "---\nname: cas-writing-tests\nmetadata:\n  managed_by: cas\n---\nline1\nline2\nline3\nline4\n",
    )
    .unwrap();
    std::fs::write(wt_refs.join("tests.md"), "reference body line 1\nreference body line 2\n")
        .unwrap();

    let claude_dmi_dir = project.path().join(".claude/skills/local-dmi");
    let codex_dmi_dir = project.path().join(".codex/skills/local-dmi");
    for dmi_dir in [&claude_dmi_dir, &codex_dmi_dir] {
        std::fs::create_dir_all(dmi_dir).unwrap();
        std::fs::write(
            dmi_dir.join("SKILL.md"),
            "---\nname: local-dmi\ndisable-model-invocation: true\n---\n\nHidden body\n",
        )
        .unwrap();
    }

    // Claude-synced non-role builtin (no disable-model-invocation) + Claude-only skill.
    // Neither may leak into Agy or Codex catalogs or overwrite Agy's builtin DMI=true.
    let claude_diag_dir = project.path().join(".claude/skills/cas-diagnosing-bugs");
    std::fs::create_dir_all(&claude_diag_dir).unwrap();
    std::fs::write(
        claude_diag_dir.join("SKILL.md"),
        "---\nname: cas-diagnosing-bugs\ndescription: Claude synced builtin\n---\n\nDiag body\n",
    )
    .unwrap();
    let claude_only_dir = project.path().join(".claude/skills/claude-only");
    std::fs::create_dir_all(&claude_only_dir).unwrap();
    std::fs::write(
        claude_only_dir.join("SKILL.md"),
        "---\nname: claude-only\ndescription: Only for Claude\n---\n\nClaude body\n",
    )
    .unwrap();

    let cwd = project.path().to_string_lossy().to_string();

    // SessionStart records catalog presence distinguishing model-visible vs DMI across harnesses.
    for (harness, session_id) in [
        ("claude", "sess-claude"),
        ("codex", "sess-codex"),
        ("agy", "sess-agy"),
    ] {
        env.set("CAS_HOOK_HARNESS", harness);
        crate::hooks::build_context(
            &HookInput {
                session_id: session_id.into(),
                cwd: cwd.clone(),
                hook_event_name: "SessionStart".into(),
                ..Default::default()
            },
            5,
            &cas_root,
        )
        .unwrap();
    }

    // 1. Claude native Skill tool (strips namespace prefix).
    env.set("CAS_HOOK_HARNESS", "claude");
    handle_post_tool_use(
        &HookInput {
            session_id: "sess-claude".into(),
            cwd: cwd.clone(),
            hook_event_name: "PostToolUse".into(),
            tool_name: Some("Skill".into()),
            tool_use_id: Some("toolu_skill_1".into()),
            tool_input: Some(json!({ "skill": "cas:cas-writing-tests" })),
            tool_response: Some(json!({ "content": "x".repeat(400) })),
            ..Default::default()
        },
        Some(&cas_root),
    )
    .unwrap();

    // 2. Claude partial Read on verified SKILL.md (exact returned bytes / 4).
    handle_post_tool_use(
        &HookInput {
            session_id: "sess-claude".into(),
            cwd: cwd.clone(),
            hook_event_name: "PostToolUse".into(),
            tool_name: Some("Read".into()),
            tool_use_id: Some("toolu_read_1".into()),
            tool_input: Some(json!({
                "file_path": wt_dir.join("SKILL.md"),
                "offset": 1,
                "limit": 2
            })),
            tool_response: Some(json!({ "content": "a".repeat(80) })),
            ..Default::default()
        },
        Some(&cas_root),
    )
    .unwrap();

    // 3. Antigravity read_file on references/* and run_command shell read.
    env.set("CAS_HOOK_HARNESS", "agy");
    handle_post_tool_use(
        &HookInput {
            session_id: "sess-agy".into(),
            cwd: cwd.clone(),
            hook_event_name: "PostToolUse".into(),
            tool_name: Some("read_file".into()),
            tool_use_id: Some("agy_read_1".into()),
            tool_input: Some(json!({ "Path": wt_refs.join("tests.md") })),
            ..Default::default()
        },
        Some(&cas_root),
    )
    .unwrap();
    handle_post_tool_use(
        &HookInput {
            session_id: "sess-agy".into(),
            cwd: cwd.clone(),
            hook_event_name: "PostToolUse".into(),
            tool_name: Some("run_command".into()),
            tool_use_id: Some("agy_cmd_1".into()),
            tool_input: Some(json!({
                "CommandLine": "cat .claude/skills/cas-writing-tests/SKILL.md"
            })),
            ..Default::default()
        },
        Some(&cas_root),
    )
    .unwrap();

    // 4. Codex Bash real read command (`sed -n`).
    env.set("CAS_HOOK_HARNESS", "codex");
    handle_post_tool_use(
        &HookInput {
            session_id: "sess-codex".into(),
            cwd: cwd.clone(),
            hook_event_name: "PostToolUse".into(),
            tool_name: Some("Bash".into()),
            tool_use_id: Some("call_codex_1".into()),
            tool_input: Some(json!({
                "command": "sed -n '1,10p' .claude/skills/cas-writing-tests/SKILL.md"
            })),
            tool_response: Some(json!({ "exitCode": 0, "stdout": "y".repeat(120) })),
            ..Default::default()
        },
        Some(&cas_root),
    )
    .unwrap();

    // 5. Negative controls: rg/echo/git mentions, failed Bash, failed Read, non-skill Read.
    for (tool_name, call_id, tool_input, tool_response) in [
        (
            "Bash",
            "neg_rg",
            json!({ "command": "rg cas-writing-tests .claude/skills/cas-writing-tests/SKILL.md" }),
            Some(json!({ "exitCode": 0 })),
        ),
        (
            "Bash",
            "neg_echo",
            json!({ "command": "echo .claude/skills/cas-writing-tests/SKILL.md" }),
            Some(json!({ "exitCode": 0 })),
        ),
        (
            "Bash",
            "neg_git",
            json!({ "command": "git log -p .claude/skills/cas-writing-tests/SKILL.md" }),
            Some(json!({ "exitCode": 0 })),
        ),
        (
            "Bash",
            "neg_fail",
            json!({ "command": "cat .claude/skills/cas-writing-tests/SKILL.md" }),
            Some(json!({ "exitCode": 1 })),
        ),
        (
            "Read",
            "neg_read_err",
            json!({ "file_path": wt_dir.join("SKILL.md") }),
            Some(json!({ "error": "permission denied" })),
        ),
        (
            "Read",
            "neg_non_skill",
            json!({ "file_path": "src/lib.rs" }),
            Some(json!({ "content": "fn main() {}" })),
        ),
    ] {
        handle_post_tool_use(
            &HookInput {
                session_id: "sess-codex".into(),
                cwd: cwd.clone(),
                hook_event_name: "PostToolUse".into(),
                tool_name: Some(tool_name.into()),
                tool_use_id: Some(call_id.into()),
                tool_input: Some(tool_input),
                tool_response,
                ..Default::default()
            },
            Some(&cas_root),
        )
        .unwrap();
    }

    let store = cas_store::SqliteSurfacedArtifactStore::open(&cas_root).unwrap();
    // Verify Seam B wrote the exact Agy normalized-command key Seam C matches on.
    assert_eq!(
        store
            .count_agy_hook_shell_reads(
                "sess-agy",
                "cas-writing-tests",
                "SKILL.md",
                &cas_store::shell_command_sha256("cat .claude/skills/cas-writing-tests/SKILL.md"),
            )
            .unwrap(),
        1
    );
    let report = store.skill_impact_v2(None, 100).unwrap();
    let wt = report
        .skills
        .iter()
        .find(|s| s.skill_name == "cas-writing-tests")
        .unwrap();
    assert_eq!(wt.invocation_count, 5);
    assert_eq!(wt.invoked_sessions, 3);
    assert_eq!(wt.channels.get("native_skill_tool").copied(), Some(1));
    assert_eq!(wt.channels.get("file_read").copied(), Some(2));
    assert_eq!(wt.channels.get("shell_read").copied(), Some(2));

    // local-dmi is installed in Claude and Codex (not Agy), and only surfaced on Codex.
    let dmi = report
        .skills
        .iter()
        .find(|s| s.skill_name == "local-dmi")
        .unwrap();
    assert_eq!(dmi.installed_sessions, 2);
    assert_eq!(dmi.surfaced_sessions, 1);
    assert_eq!(dmi.invoked_sessions, 0);

    // claude-only in .claude/skills/ must NEVER leak into Codex or Agy catalogs.
    let claude_only = report
        .skills
        .iter()
        .find(|s| s.skill_name == "claude-only")
        .unwrap();
    assert_eq!(claude_only.installed_sessions, 1);
    assert_eq!(claude_only.surfaced_sessions, 1);

    // Agy SessionStart must keep non-role builtin `cas-diagnosing-bugs` at model_visible=0
    // even when `.claude/skills/cas-diagnosing-bugs/SKILL.md` exists without DMI.
    let conn = cas_store::shared_db::shared_connection(&cas_root.join("cas.db")).unwrap();
    let db = conn.lock().unwrap();
    let agy_diag_visible: i64 = db
        .query_row(
            "SELECT m.model_visible
             FROM session_skill_catalogs c
             JOIN skill_catalog_members m ON m.catalog_sha256 = c.catalog_sha256
             WHERE c.session_id = 'sess-agy' AND m.skill_name = 'cas-diagnosing-bugs'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        agy_diag_visible, 0,
        "Agy non-role builtin must stay model_visible=0 when .claude/skills exists"
    );
    let agy_worker_visible: i64 = db
        .query_row(
            "SELECT m.model_visible
             FROM session_skill_catalogs c
             JOIN skill_catalog_members m ON m.catalog_sha256 = c.catalog_sha256
             WHERE c.session_id = 'sess-agy' AND m.skill_name = 'cas-worker'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(agy_worker_visible, 1, "Agy role builtin must stay model_visible=1");

    let catalog_visibility = |db: &rusqlite::Connection, session_id: &str, skill: &str| {
        use rusqlite::OptionalExtension;
        db.query_row(
            "SELECT m.model_visible
             FROM session_skill_catalogs c
             JOIN skill_catalog_members m ON m.catalog_sha256 = c.catalog_sha256
             WHERE c.session_id = ?1 AND m.skill_name = ?2",
            rusqlite::params![session_id, skill],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .unwrap()
    };

    // Negative control (cas-6093): uninstalled user-optional builtins must not be
    // recorded on a non-frontend repo, while user-installed builtins remain recorded.
    for (session_id, expected_user_visible) in [
        ("sess-claude", 1),
        ("sess-codex", 1),
        ("sess-agy", 0),
    ] {
        for opt_skill in ["cas-frontend-engineering", "cas-technical-drawing"] {
            assert_eq!(
                catalog_visibility(&db, session_id, opt_skill),
                None,
                "{session_id} must omit uninstalled user-optional builtin {opt_skill}"
            );
        }
        for user_skill in ["fallow", "cas-playwright-debug"] {
            assert_eq!(
                catalog_visibility(&db, session_id, user_skill),
                Some(expected_user_visible),
                "{session_id} must still record user-installed builtin {user_skill}"
            );
        }
    }
    drop(db);

    // Installing an optional skill in the project's harness skill directory records it
    // for that harness without leaking into other harnesses.
    let fe_dir = project.path().join(".claude/skills/cas-frontend-engineering");
    std::fs::create_dir_all(&fe_dir).unwrap();
    std::fs::write(
        fe_dir.join("SKILL.md"),
        "---\nname: cas-frontend-engineering\ndescription: Project optional skill\n---\n\nBody\n",
    )
    .unwrap();
    for (harness, session_id) in [
        ("claude", "sess-claude-project-opt"),
        ("codex", "sess-codex-project-opt"),
    ] {
        env.set("CAS_HOOK_HARNESS", harness);
        crate::hooks::build_context(
            &HookInput {
                session_id: session_id.into(),
                cwd: cwd.clone(),
                hook_event_name: "SessionStart".into(),
                ..Default::default()
            },
            5,
            &cas_root,
        )
        .unwrap();
    }

    // Opting in via `~/.cas/config.toml` `[skills].optional` includes the user-optional skill.
    let host_cas = env.home().join(".cas");
    std::fs::create_dir_all(&host_cas).unwrap();
    std::fs::write(
        host_cas.join("config.toml"),
        "[skills]\noptional = [\"cas-technical-drawing\"]\n",
    )
    .unwrap();
    env.set("CAS_HOOK_HARNESS", "claude");
    crate::hooks::build_context(
        &HookInput {
            session_id: "sess-claude-user-opt".into(),
            cwd: cwd.clone(),
            hook_event_name: "SessionStart".into(),
            ..Default::default()
        },
        5,
        &cas_root,
    )
    .unwrap();

    let db = conn.lock().unwrap();
    assert_eq!(
        catalog_visibility(&db, "sess-claude-project-opt", "cas-frontend-engineering"),
        Some(1),
        "project-installed optional skill must be recorded for its harness"
    );
    assert_eq!(
        catalog_visibility(&db, "sess-claude-project-opt", "cas-technical-drawing"),
        None,
        "uninstalled user-optional skill must remain absent"
    );
    assert_eq!(
        catalog_visibility(&db, "sess-codex-project-opt", "cas-frontend-engineering"),
        None,
        "Claude project optional skill must not leak into Codex catalog"
    );
    assert_eq!(
        catalog_visibility(&db, "sess-claude-user-opt", "cas-technical-drawing"),
        Some(1),
        "user-level [skills].optional opt-in must be recorded at SessionStart"
    );
    assert_eq!(
        catalog_visibility(&db, "sess-claude-user-opt", "cas-frontend-engineering"),
        Some(1),
        "project-installed optional skill stays recorded alongside user opt-in"
    );
}
