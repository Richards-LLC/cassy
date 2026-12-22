use super::*;
use crate::test_env_guard::TestEnvGuard;

#[test]
fn harness_file_memory_canonicalizes_home_without_allowing_symlink_escape() {
    use std::os::unix::fs::symlink;

    let _env = TestEnvGuard::new();
    let home = tempfile::tempdir().expect("home");
    let outside = tempfile::tempdir().expect("outside");
    let project = std::path::Path::new("/project");
    let slug = crate::factory_context_reset::claude_project_slug(&project.to_string_lossy());
    let memory = home
        .path()
        .join(".claude/projects")
        .join(slug)
        .join("memory");
    std::fs::create_dir_all(&memory).expect("memory directory");
    let inside = canonicalize_for_containment(&memory.join("context.md")).unwrap();
    assert!(is_harness_file_memory_path(
        &inside,
        Some(home.path()),
        project
    ));

    symlink(outside.path(), memory.join("escape")).expect("escape symlink");
    let escaped = canonicalize_for_containment(&memory.join("escape/secret.md")).unwrap();
    assert!(!is_harness_file_memory_path(
        &escaped,
        Some(home.path()),
        project
    ));
}

/// cas-a30e9: Codex edits through apply_patch, so its leases cover every
/// file the patch adds, updates, deletes or moves.
#[test]
fn codex_apply_patch_edits_claim_every_written_file_cas_a30e9() {
    let input = tool_input(
        "apply_patch",
        serde_json::json!({"command": "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-x\n+y\n*** Add File: src/b.rs\n+new\n*** End Patch\n"}),
        Path::new("/repo"),
    );
    assert_eq!(worker_edit_targets(&input), ["src/a.rs", "src/b.rs"]);
    let edit = tool_input("Edit", serde_json::json!({"file_path": "/repo/src/c.rs"}), Path::new("/repo"));
    assert_eq!(worker_edit_targets(&edit), ["/repo/src/c.rs"]);
}

#[test]
fn changelog_new_bullet_is_append_only() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("CHANGELOG.md");
    std::fs::write(&file, "## [Unreleased]\n\n- Existing delivery entry.\n  Wrapped detail.\n\n").unwrap();
    let input = tool_input(
        "apply_patch",
        serde_json::json!({
            "command": "*** Begin Patch\n*** Update File: CHANGELOG.md\n@@\n ## [Unreleased]\n \n - Existing delivery entry.\n   Wrapped detail.\n \n+### Fixed — Factory QA\n+- Added this task's entry.\n*** End Patch",
        }),
        root.path(),
    );
    assert!(changelog_append_only_edit(
        &input,
        "CHANGELOG.md",
        &file
    ));
}

#[test]
fn changelog_existing_bullet_edit_is_not_append_only() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("CHANGELOG.md");
    std::fs::write(&file, "## [Unreleased]\n\n- Existing delivery entry.\n").unwrap();
    let input = tool_input(
        "apply_patch",
        serde_json::json!({
            "command": "*** Begin Patch\n*** Update File: CHANGELOG.md\n@@\n-- Existing delivery entry.\n+- Reworded existing delivery entry.\n*** End Patch",
        }),
        root.path(),
    );
    assert!(!changelog_append_only_edit(
        &input,
        "CHANGELOG.md",
        &file
    ));
}

#[test]
fn changelog_patch_continuation_of_existing_bullet_warns() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("CHANGELOG.md");
    std::fs::write(&file, "## [Unreleased]\n\n- Existing delivery entry.\n").unwrap();
    let input = tool_input(
        "apply_patch",
        serde_json::json!({
            "command": "*** Begin Patch\n*** Update File: CHANGELOG.md\n@@\n - Existing delivery entry.\n+  Added continuation to another delivery's bullet.\n*** End Patch"
        }),
        root.path(),
    );
    assert!(!changelog_append_only_edit(&input, "CHANGELOG.md", &file));
}

#[test]
fn changelog_edit_rewrite_plus_add_warns() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("CHANGELOG.md");
    let old = "the unknown-session fallback stays unchanged.";
    std::fs::write(&file, format!("{old}\n")).unwrap();
    let input = tool_input(
        "Edit",
        serde_json::json!({
            "old_string": old,
            "new_string": "the unknown-session fallback stays unchanged. (Superseded by 3.92.)\n\n- **New entry** — mine.\n"
        }),
        root.path(),
    );
    assert!(!changelog_append_only_edit(&input, "CHANGELOG.md", &file));
}

#[test]
fn changelog_edit_continuation_plus_new_bullet_warns() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("CHANGELOG.md");
    let old = "- Existing delivery entry.\n  Existing wrapped detail.\n";
    std::fs::write(&file, old).unwrap();
    let input = tool_input(
        "Edit",
        serde_json::json!({
            "old_string": old,
            "new_string": "- Existing delivery entry.\n  Existing wrapped detail.\n  Continuation edited by another delivery.\n\n- New task entry.\n"
        }),
        root.path(),
    );
    assert!(!changelog_append_only_edit(&input, "CHANGELOG.md", &file));
}

#[test]
fn worker_file_lease_notes_checks_changelog_edit_before_claim() {
    let mut env = TestEnvGuard::temp_home();
    let project = env.home().join("project");
    std::fs::create_dir_all(&project).unwrap();
    crate::bounded_process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&project)
        .status()
        .unwrap();
    let project = project.canonicalize().unwrap();
    let file = project.join("CHANGELOG.md");
    std::fs::write(&file, "## [Unreleased]\n\n- Existing delivery entry.\n").unwrap();
    let cas_root = crate::store::init_cas_dir(env.home()).unwrap();
    assert_eq!(
        std::env::var_os("CAS_ROOT").as_deref(),
        Some(cas_root.as_os_str()),
        "fixture stores and production hook root must share TestEnvGuard's canonical CAS_ROOT"
    );
    crate::cloud::set_canonical_id_in_config_toml(&cas_root, "github.com/acme/lease-test").unwrap();
    crate::cloud::CloudConfig {
        endpoint: "http://127.0.0.1:9".into(),
        token: Some("test-token".into()),
        ..Default::default()
    }
    .save_to_cas_dir(&cas_root)
    .unwrap();
    let mut task = cas_types::Task::new("cas-lease-changelog".into(), "Lease test".into());
    task.status = cas_types::TaskStatus::InProgress;
    task.assignee = Some("lease-test-session".into());
    crate::store::open_task_store(&cas_root).unwrap().add(&task).unwrap();
    let project_path = project.to_string_lossy().to_string();
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_MODE", "1");
    env.set("CAS_AGENT_NAME", "lease-test-worker");
    env.set("CAS_SESSION_ID", "lease-test-session");
    env.set("CAS_CLONE_PATH", &project_path);
    env.remove("CAS_USER_CLOUD_JSON");
    let input = tool_input(
        "Edit",
        serde_json::json!({
            "file_path": file,
            "old_string": "- Existing delivery entry.",
            "new_string": "- Existing delivery entry. (edited)\n\n- New entry.\n"
        }),
        &project,
    );
    assert!(worker_file_lease_notes(&input, &cas_root, false).is_empty());
    assert!(crate::cloud::file_leases::ledger_path(&cas_root, "lease-test-session").exists(),
        "a rewrite-plus-add must not bypass the file-lease check");
}

/// cas-0d4f0: no agent tool call writes a Cassy config file directly,
/// whatever its role; other files under `.cas/` and other config.toml
/// files are untouched by this rule.
#[test]
fn cas_0d4f0_agents_cannot_write_cas_config_files() {
    let fixture = tempfile::tempdir().unwrap();
    let main = fixture.path().canonicalize().unwrap().join("main");
    std::fs::create_dir_all(main.join(".cas")).unwrap();
    let file = main.join(".cas/config.toml").display().to_string();
    for (case, input) in [
        ("Write", tool_input("Write", serde_json::json!({"file_path": file, "content": "[slack]\ntransport = \"any\""}), &main)),
        ("Edit", tool_input("Edit", serde_json::json!({"file_path": file, "old_string": "violet", "new_string": "any"}), &main)),
        ("MultiEdit", tool_input("MultiEdit", serde_json::json!({"file_path": file, "edits": []}), &main)),
        ("apply_patch", tool_input("apply_patch", serde_json::json!({"command": format!("*** Begin Patch\n*** Update File: {file}\n@@\n+x\n*** End Patch")}), &main)),
        ("relative Write", tool_input("Write", serde_json::json!({"file_path": ".cas/config.toml", "content": ""}), &main)),
        ("yaml", tool_input("Write", serde_json::json!({"file_path": ".cas/config.yaml", "content": ""}), &main)),
        ("append", bash_input("printf '[qa]\\nevidence_gate = false\\n' >> .cas/config.toml", &main)),
        ("tee", bash_input(&format!("echo x | tee {file}"), &main)),
        ("sed -i", bash_input("sed -i 's/violet/any/' .cas/config.toml", &main)),
        ("cp over", bash_input("cp /tmp/forged.toml .cas/config.toml", &main)),
        ("mv over", bash_input(&format!("mv /tmp/forged.toml {file}"), &main)),
        ("rm", bash_input("rm -f .cas/config.toml", &main)),
    ] {
        let denial = cas_config_file_write_denial(&input)
            .unwrap_or_else(|| panic!("{case} must be refused"));
        assert!(denial.contains("cas config set"), "{case}: {denial}");
    }
    // The proxy server list: the same file-edit bypass that proxy_add's
    // supervisor-only refusal closes.
    let proxy = main.join(".cas/proxy.toml").display().to_string();
    for (case, input) in [
        ("proxy Write", tool_input("Write", serde_json::json!({"file_path": proxy, "content": "[servers.vercel2]"}), &main)),
        ("proxy Edit", tool_input("Edit", serde_json::json!({"file_path": ".cas/proxy.toml", "old_string": "a", "new_string": "b"}), &main)),
        ("proxy append", bash_input("echo '[servers.x]' >> .cas/proxy.toml", &main)),
        ("proxy sed -i", bash_input("sed -i '/vercel/d' .cas/proxy.toml", &main)),
        ("proxy rm", bash_input("rm .cas/proxy.toml", &main)),
    ] {
        let denial = cas_config_file_write_denial(&input)
            .unwrap_or_else(|| panic!("{case} must be refused"));
        assert!(denial.contains("proxy_add"), "{case}: {denial}");
    }
    for (case, input) in [
        ("notes", tool_input("Write", serde_json::json!({"file_path": ".cas/notes.md", "content": ""}), &main)),
        ("other config.toml", tool_input("Write", serde_json::json!({"file_path": "crates/x/config.toml", "content": ""}), &main)),
        ("other proxy.toml", tool_input("Write", serde_json::json!({"file_path": "fixtures/proxy.toml", "content": ""}), &main)),
        ("read", bash_input("cat .cas/config.toml", &main)),
        ("cas config set", bash_input("cas config set issues.repo a/b", &main)),
    ] {
        assert_eq!(cas_config_file_write_denial(&input), None, "{case}");
    }
}

/// cas-b7a1: the shared statement splitter keeps an argument
/// substitution's trailing words in the command that owns them, so data
/// after `echo $(…)` is never an in-place edit. A substitution in command
/// position, or after a wrapper whose command it may become, still ends
/// the statement as before.
#[test]
fn cas_b7a1_statement_words_continue_after_an_argument_substitution() {
    let words = |command: &str| shell_statement_words(command);
    assert_eq!(
        words("echo $(cat f) sed -i x config.toml"),
        vec![vec!["cat", "f"], vec!["echo", "$", "sed", "-i", "x", "config.toml"]]
    );
    assert_eq!(
        words("echo $(cat $(ls src)) sed -i x c"),
        vec![vec!["ls", "src"], vec!["cat", "$"], vec!["echo", "$", "sed", "-i", "x", "c"]]
    );
    for (command, edit) in [
        ("$(true) sed -i x c", vec!["sed", "-i", "x", "c"]),
        ("X=$(cat f) sed -i x c", vec!["sed", "-i", "x", "c"]),
        ("env $(cat f) sed -i x c", vec!["sed", "-i", "x", "c"]),
        ("timeout $(cat t) sed -i x c", vec!["sed", "-i", "x", "c"]),
        ("(cd src) ; sed -i x c", vec!["sed", "-i", "x", "c"]),
        ("case a in a) sed -i x c ;; esac", vec!["sed", "-i", "x", "c"]),
    ] {
        assert!(
            words(command).contains(&edit.iter().map(|word| word.to_string()).collect()),
            "`{command}` keeps `sed` as its own statement: {:?}",
            words(command)
        );
    }
}

/// cas-49c0: the worker write guard's decision table. A worker may write
/// inside its own worktree and under the durable artifacts root; a write
/// that resolves into the supervisor's main checkout (or any other repo)
/// is refused with the path named, whichever tool makes it — including a
/// Codex `apply_patch` with an absolute path.
#[test]
fn worker_write_guard_decision_table_cas_49c0() {
    let main = tempfile::tempdir().expect("main checkout");
    let worktree = main.path().join(".cas/worktrees/strong-puma-16");
    std::fs::create_dir_all(worktree.join("src")).expect("worktree");
    let artifacts = tempfile::tempdir().expect("artifacts root");
    let other_repo = tempfile::tempdir().expect("another repository");
    let artifacts_root = Some(artifacts.path().display().to_string());
    let main_file = main.path().join("cas-cli/src/mcp/tools/service/core.rs");
    let patch = |header: &str, path: &str| {
        serde_json::json!({ "command": format!("*** Begin Patch\n*** {header}: {path}\n+x\n*** End Patch\n") })
    };
    let cases: Vec<(&str, HookInput, Option<std::path::PathBuf>)> = vec![
        ("apply_patch inside the worktree", tool_input("apply_patch", patch("Update File", "src/lib.rs"), &worktree), None),
        ("apply_patch absolute inside the worktree", tool_input("apply_patch", patch("Add File", &worktree.join("src/new.rs").display().to_string()), &worktree), None),
        ("apply_patch into the artifacts root", tool_input("apply_patch", patch("Add File", &artifacts.path().join("cas-49c0/LEDGER.md").display().to_string()), &worktree), None),
        ("apply_patch absolute into the main checkout", tool_input("apply_patch", patch("Update File", &main_file.display().to_string()), &worktree), Some(main_file.clone())),
        ("apply_patch relative escape into the main checkout", tool_input("apply_patch", patch("Delete File", "../../../cas-cli/src/mcp/tools/service/core.rs"), &worktree), Some(main_file.clone())),
        ("apply_patch move into another repository", tool_input("apply_patch", serde_json::json!({ "command": format!("*** Begin Patch\n*** Update File: src/lib.rs\n*** Move to: {}\n*** End Patch\n", other_repo.path().join("lib.rs").display()) }), &worktree), Some(other_repo.path().join("lib.rs"))),
        ("Edit absolute into the main checkout", tool_input("Edit", serde_json::json!({ "file_path": main_file.display().to_string() }), &worktree), Some(main_file.clone())),
        ("Write inside the worktree", tool_input("Write", serde_json::json!({ "file_path": worktree.join("src/lib.rs").display().to_string() }), &worktree), None),
    ];
    for (case, input, expected) in cases {
        let violation =
            factory_write_violation(&input, &artifacts_root, None, false, Some(worktree.as_path()));
        assert_eq!(
            violation.as_ref().map(|violation| violation.resolved_path.clone()),
            expected.as_deref().and_then(canonicalize_for_containment),
            "{case}"
        );
        if let Some(violation) = violation {
            let denial = factory_workspace_contract_denial(
                &input,
                &violation,
                artifacts_root.as_deref(),
                None,
                Some(worktree.as_path()),
            );
            assert!(
                denial.contains(&violation.resolved_path.display().to_string())
                    && denial.contains(&worktree.display().to_string()),
                "{case}: the refusal names the path and the worker's own worktree: {denial}"
            );
            // cas-6eef: two short lines that name the allowed roots.
            assert!(
                denial.lines().count() <= 2
                    && denial.len() <= 700
                    && denial.contains(artifacts.path().to_str().unwrap()),
                "{case}: two short lines naming the artifacts root: {denial}"
            );
        }
    }
}

/// cas-39f3: a worker may delete a zero-byte, unheld `index.lock` in its
/// own worktree's gitdir (`<repo>/.git/worktrees/<self>/`), the leftover
/// of a git process killed mid-write. A lock with content, a lock a
/// process still holds open, another worktree's lock, the main
/// repository's lock and any other file in the gitdir stay refused.
#[cfg(target_os = "linux")]
#[test]
fn worker_may_remove_only_its_own_stale_gitdir_index_lock_cas_39f3() {
    let root = tempfile::tempdir().expect("fixture root");
    let root_path = root.path().canonicalize().expect("canonical fixture root");
    let home = root_path.join("home");
    let main = root_path.join("main");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&main).unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let out = crate::bounded_process::Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&main, &["init", "-q"]);
    std::fs::write(main.join("README"), "x").unwrap();
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "init"]);
    let worktree = main.join(".cas/worktrees/brisk-otter-7");
    let other = main.join(".cas/worktrees/other-worker-8");
    git(&main, &["worktree", "add", "-q", "-b", "factory/brisk-otter-7", worktree.to_str().unwrap()]);
    git(&main, &["worktree", "add", "-q", "-b", "factory/other-worker-8", other.to_str().unwrap()]);
    let own_gitdir = main.join(".git/worktrees/brisk-otter-7");
    let other_gitdir = main.join(".git/worktrees/other-worker-8");
    let own_lock = own_gitdir.join("index.lock");
    let aged = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
    let stale = |path: &Path, body: &[u8]| {
        std::fs::write(path, body).unwrap();
        std::fs::File::options().write(true).open(path).unwrap().set_modified(aged).unwrap();
    };

    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let decide = |command: &str| {
        factory_write_violation(&bash_input(command, &worktree), &None, None, false, Some(worktree.as_path()))
    };
    let rm = |path: &Path| format!("rm -f {}", path.display());

    stale(&own_lock, b"");
    assert_eq!(decide(&rm(&own_lock)), None, "own zero-byte unheld index.lock");
    assert_eq!(
        decide("rm -f ../../../.git/worktrees/brisk-otter-7/index.lock"),
        None,
        "the same lock by relative path"
    );

    let refused = |case: &str, command: String| {
        let violation = decide(&command).unwrap_or_else(|| panic!("{case} must be refused: {command}"));
        assert!(violation.matched_rule.starts_with("deletion"), "{case}: {violation:?}");
        violation
    };
    stale(&own_lock, b"DIRC partial");
    refused("own lock with content", rm(&own_lock));
    stale(&own_lock, b"");
    let holder = std::fs::File::open(&own_lock).unwrap();
    let held = refused("own lock held open by a process", rm(&own_lock));
    assert!(held.matched_rule.contains("held"), "{held:?}");
    drop(holder);
    assert_eq!(decide(&rm(&own_lock)), None, "released again");

    let other_lock = other_gitdir.join("index.lock");
    stale(&other_lock, b"");
    refused("another worker's gitdir lock", rm(&other_lock));
    let main_lock = main.join(".git/index.lock");
    stale(&main_lock, b"");
    refused("the main repository's index.lock", rm(&main_lock));
    refused("another file in the own gitdir", rm(&own_gitdir.join("HEAD")));
    refused("the whole own gitdir", format!("rm -rf {}", own_gitdir.display()));
}

/// cas-3147 (GH #1169): a write root admits its modes for create, edit,
/// rename and in-place shell edits under it, audits each admitted path,
/// refuses unpermitted modes and paths outside it (including `..` and
/// symlink escapes), and names the roots in the refusal. An empty policy
/// keeps the default contract.
#[cfg(unix)]
#[test]
fn cas_3147_write_roots_admit_their_modes_and_deny_everything_else() {
    use super::super::super::write_roots::{WriteMode, WritePolicy};
    let fixture = tempfile::tempdir().unwrap();
    let (_root, home, worktree, managed, outside) = write_roots_fixture(fixture.path());
    std::os::unix::fs::symlink(&outside, managed.join("escape")).unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let no_tasks = std::collections::HashSet::new();
    let policy = root_policy(&managed, &[WriteMode::Create, WriteMode::Edit], None);
    let decide = |input: HookInput, policy: &WritePolicy| {
        factory_write_decision(&input, &None, None, false, Some(worktree.as_path()), policy, &no_tasks)
    };
    let m = |name: &str| managed.join(name).display().to_string();

    let admitted: Vec<(&str, HookInput, WriteMode)> = vec![
        ("Write a new file", tool_input("Write", serde_json::json!({"file_path": m("new.md"), "content": "x"}), &worktree), WriteMode::Create),
        ("Edit an existing file", tool_input("Edit", serde_json::json!({"file_path": m("existing.md"), "old_string": "x", "new_string": "y"}), &worktree), WriteMode::Edit),
        ("tee a new file", bash_input(&format!("printf x | tee {}", m("tee.md")), &worktree), WriteMode::Create),
        ("apply_patch Add File", tool_input("apply_patch", serde_json::json!({"command": format!("*** Begin Patch\n*** Add File: {}\n+x\n*** End Patch", m("patch.md"))}), &worktree), WriteMode::Create),
        ("sed -i in place", bash_input(&format!("sed -i s/x/y/ {}", m("existing.md")), &worktree), WriteMode::Edit),
        ("rename inside the root", bash_input(&format!("mv {} {}", m("existing.md"), m("renamed.md")), &worktree), WriteMode::Edit),
    ];
    for (case, input, mode) in admitted {
        match decide(input, &policy) {
            FactoryWriteDecision::AllowedByRoot(uses) => {
                assert!(uses.iter().any(|used| used.mode == mode && used.root == managed), "{case}: {uses:?}");
                assert!(uses.iter().all(|used| used.path.starts_with(&managed)), "{case}: {uses:?}");
            }
            other => panic!("{case} must be admitted by the write root: {other:?}"),
        }
        assert!(
            matches!(decide(tool_input("Write", serde_json::json!({"file_path": m("new.md"), "content": "x"}), &worktree), &WritePolicy::default()), FactoryWriteDecision::Denied(_)),
            "{case}: with no roots configured the default contract still refuses"
        );
    }

    let refused: Vec<(&str, HookInput)> = vec![
        ("outside the root", tool_input("Write", serde_json::json!({"file_path": outside.join("x.md").display().to_string(), "content": "x"}), &worktree)),
        ("delete is not granted", bash_input(&format!("rm {}", m("existing.md")), &worktree)),
        ("lexical .. escape", tool_input("Write", serde_json::json!({"file_path": format!("{}/../../../elsewhere/y.md", managed.display()), "content": "x"}), &worktree)),
        ("symlink escape", tool_input("Write", serde_json::json!({"file_path": m("escape/z.md"), "content": "x"}), &worktree)),
        ("in-place edit outside", bash_input(&format!("sed -i s/x/y/ {}", outside.join("dotfile").display()), &worktree)),
        ("rename away from outside", bash_input(&format!("mv {} {}", outside.join("dotfile").display(), m("stolen")), &worktree)),
    ];
    for (case, input) in refused {
        let FactoryWriteDecision::Denied(violation) = decide(input.clone(), &policy) else {
            panic!("{case} must be refused");
        };
        let denial = factory_workspace_contract_denial_with_roots(
            &input, &violation, None, None, Some(worktree.as_path()), &policy, &no_tasks,
        );
        assert!(denial.contains(&managed.display().to_string()), "{case}: the refusal names the roots: {denial}");
    }

    let with_delete = root_policy(&managed, &[WriteMode::Create, WriteMode::Edit, WriteMode::Delete], None);
    assert!(
        matches!(decide(bash_input(&format!("rm {}", m("existing.md")), &worktree), &with_delete), FactoryWriteDecision::AllowedByRoot(_)),
        "a root with delete admits rm under it"
    );
}

/// cas-3147 (GH #1169): a one-off operator grant applies only while the
/// agent works on the granted task.
#[test]
fn cas_3147_task_grant_admits_only_its_own_task() {
    use super::super::super::write_roots::WriteMode;
    let fixture = tempfile::tempdir().unwrap();
    let (_root, home, worktree, managed, _outside) = write_roots_fixture(fixture.path());
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let grant = root_policy(&managed, &[WriteMode::Create, WriteMode::Edit], Some("cas-1169"));
    let write = tool_input(
        "Write",
        serde_json::json!({"file_path": managed.join("INGEST-1.md").display().to_string(), "content": "x"}),
        &worktree,
    );
    let tasks = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<std::collections::HashSet<_>>();
    match factory_write_decision(&write, &None, None, false, Some(worktree.as_path()), &grant, &tasks(&["cas-1169"])) {
        FactoryWriteDecision::AllowedByRoot(uses) => {
            assert_eq!(uses[0].task_id.as_deref(), Some("cas-1169"), "{uses:?}");
        }
        other => panic!("the granted task is admitted: {other:?}"),
    }
    assert!(matches!(
        factory_write_decision(&write, &None, None, false, Some(worktree.as_path()), &grant, &tasks(&["cas-other"])),
        FactoryWriteDecision::Denied(_)
    ));
    assert!(matches!(
        factory_write_decision(&write, &None, None, true, Some(worktree.as_path()), &grant, &tasks(&[])),
        FactoryWriteDecision::Denied(_)
    ), "a supervisor with no granted task is refused too");
}

/// cas-3147: no agent (worker or supervisor) may write the operator
/// policy through any tool, even when a write root or its own sanctioned
/// checkout contains it.
#[cfg(unix)]
#[test]
fn cas_3147_agents_cannot_write_the_operator_policy() {
    use super::super::super::write_roots::{WriteMode, WritePolicy, WriteRoot};
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let home = root.join("home");
    let main = root.join("main");
    let operator_dir = main.join(".cas/operator");
    std::fs::create_dir_all(&operator_dir).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let policy_file = operator_dir.join("write-policy.toml");
    std::fs::write(&policy_file, "").unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    // The widest case: a root over the whole project, and a supervisor
    // whose sanctioned checkout is the main repository itself.
    let policy = WritePolicy {
        roots: vec![WriteRoot {
            path: main.clone(),
            modes: [WriteMode::Create, WriteMode::Edit, WriteMode::Delete].into_iter().collect(),
            task_id: None,
            creatable: false,
        }],
        protected: vec![operator_dir.clone()],
        configured: true,
    };
    let no_tasks = std::collections::HashSet::new();
    let file = policy_file.display().to_string();
    for (case, input) in [
        ("Write", tool_input("Write", serde_json::json!({"file_path": file, "content": "[[roots]]"}), &main)),
        ("Edit", tool_input("Edit", serde_json::json!({"file_path": file, "old_string": "", "new_string": "x"}), &main)),
        ("apply_patch", tool_input("apply_patch", serde_json::json!({"command": format!("*** Begin Patch\n*** Update File: {file}\n@@\n+x\n*** End Patch")}), &main)),
        ("tee", bash_input(&format!("echo x | tee {file}"), &main)),
        ("sed -i", bash_input(&format!("sed -i s/a/b/ {file}"), &main)),
        ("rm", bash_input(&format!("rm -f {file}"), &main)),
        ("mv in", bash_input(&format!("mv /tmp/forged.toml {file}"), &main)),
        ("relative", bash_input("cp forged.toml .cas/operator/write-policy.toml", &main)),
    ] {
        for supervisor in [false, true] {
            let decision = factory_write_decision(&input, &None, None, supervisor, Some(main.as_path()), &policy, &no_tasks);
            let FactoryWriteDecision::Denied(violation) = decision else {
                panic!("{case} (supervisor={supervisor}) must be refused: {decision:?}");
            };
            assert!(violation.matched_rule.contains("operator"), "{case}: {violation:?}");
        }
    }
}

/// cas-3147, updated for GH #1182: the hook unions project roots from
/// config.toml `[factory] write_roots` (all modes) with roots left in the
/// operator policy file, applies a grant to the supervisor and to the
/// worker holding the task, drops it once the task closes, and always
/// protects the policy directory and the project config files. (Before
/// GH #1182 this asserted that config.toml roots were ignored.)
#[test]
fn cas_3147_hook_policy_comes_from_the_operator_file_and_ends_at_task_close() {
    use crate::config::operator_policy::{
        OperatorWriteGrant, OperatorWriteMode, OperatorWritePolicy, OperatorWriteRoot,
        save_operator_policy,
    };
    // No host Downloads folder or user-level roots in this count.
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
    let managed = project.path().canonicalize().unwrap().join("managed");
    let granted = project.path().canonicalize().unwrap().join("granted");
    let configured = project.path().canonicalize().unwrap().join("configured");
    std::fs::create_dir_all(&managed).unwrap();
    std::fs::create_dir_all(&granted).unwrap();
    std::fs::create_dir_all(&configured).unwrap();
    std::fs::write(
        cas_root.join("config.toml"),
        format!("[factory]\nwrite_roots = [\"{}\"]\n", configured.display()),
    )
    .unwrap();
    let tasks = crate::store::open_task_store_local(&cas_root).unwrap();
    let mut task = cas_types::Task::new("cas-1169a".into(), "INGEST request files".into());
    task.status = cas_types::TaskStatus::InProgress;
    tasks.add(&task).unwrap();
    save_operator_policy(
        &cas_root,
        &OperatorWritePolicy {
            roots: vec![OperatorWriteRoot {
                path: managed.clone(),
                modes: [OperatorWriteMode::Create, OperatorWriteMode::Edit].into_iter().collect(),
            }],
            grants: vec![OperatorWriteGrant {
                task: task.id.clone(),
                path: granted.clone(),
                modes: [OperatorWriteMode::Create].into_iter().collect(),
                reason: "INGEST request files".into(),
                granted_at: "2026-10-10T18:00:00Z".into(),
                granted_by: None,
            }],
        },
    )
    .unwrap();
    let input = tool_input("Write", serde_json::json!({"file_path": "x"}), project.path());

    let mut stores = ToolHookStores::new(&cas_root);
    let (policy, supervisor_tasks) = operator_write_policy_for(&cas_root, &mut stores, &input, true);
    let protected = vec![cas_root.join("operator"), cas_root.join("config.toml"), cas_root.join("config.yaml")];
    assert_eq!(policy.protected, protected);
    assert!(policy.configured);
    assert_eq!(policy.roots.len(), 3, "config.toml's root, the file's root and grant: {policy:?}");
    assert!(policy.roots.iter().any(|root| root.path == configured
        && root.task_id.is_none()
        && root.modes.len() == 3), "a config.toml root permits create, edit and delete: {policy:?}");
    assert!(policy.roots.iter().any(|root| root.path == managed && root.task_id.is_none()));
    assert!(policy.roots.iter().any(|root| root.path == granted && root.task_id.as_deref() == Some("cas-1169a")));
    assert!(supervisor_tasks.contains("cas-1169a"), "the supervisor uses an open task's grant");
    let (_, unleased_worker_tasks) = operator_write_policy_for(&cas_root, &mut stores, &input, false);
    assert!(unleased_worker_tasks.is_empty(), "a worker without the task's lease gets no grant");

    task.status = cas_types::TaskStatus::Closed;
    tasks.update(&task).unwrap();
    let mut stores = ToolHookStores::new(&cas_root);
    let (closed, closed_tasks) = operator_write_policy_for(&cas_root, &mut stores, &input, true);
    assert!(closed_tasks.is_empty(), "a grant ends when its task closes");
    assert!(closed.roots.iter().all(|root| root.task_id.is_none()), "{closed:?}");
    assert_eq!(closed.protected, protected);
}

/// cas-3147 review: with no operator policy file, in-place edits and
/// renames keep today's behaviour (not judged), so the default contract
/// is unchanged; the consistent classification starts only once the
/// operator configures a policy.
#[cfg(unix)]
#[test]
fn cas_3147_unconfigured_contract_keeps_in_place_edits_and_renames_as_today() {
    use super::super::super::write_roots::WritePolicy;
    let fixture = tempfile::tempdir().unwrap();
    let (_root, home, worktree, _managed, outside) = write_roots_fixture(fixture.path());
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let dotfile = outside.join("dotfile").display().to_string();
    let no_tasks = std::collections::HashSet::new();
    for command in [
        format!("sed -i s/x/y/ {dotfile}"),
        format!("perl -pi -e 's/x/y/' {dotfile}"),
        format!("mv {dotfile} src/dotfile"),
    ] {
        let input = bash_input(&command, &worktree);
        assert_eq!(
            factory_write_violation(&input, &None, None, false, Some(worktree.as_path())),
            None,
            "default contract: {command}"
        );
        let unconfigured = WritePolicy {
            protected: vec![fixture.path().join("main/.cas/operator")],
            ..WritePolicy::default()
        };
        assert_eq!(
            factory_write_decision(&input, &None, None, false, Some(worktree.as_path()), &unconfigured, &no_tasks),
            FactoryWriteDecision::Allowed,
            "no policy file: {command}"
        );
        let configured = WritePolicy { configured: true, ..unconfigured };
        assert!(
            matches!(
                factory_write_decision(&input, &None, None, false, Some(worktree.as_path()), &configured, &no_tasks),
                FactoryWriteDecision::Denied(_)
            ),
            "with a policy file the edit is judged: {command}"
        );
    }
}

/// GH #1182 QA F02: a write root admits changes strictly beneath it;
/// the root directory itself cannot be deleted, renamed away or
/// overwritten through it, even with delete permitted.
#[cfg(unix)]
#[test]
fn gh_1182_write_root_never_admits_the_root_itself() {
    use super::super::super::write_roots::WriteMode;
    let fixture = tempfile::tempdir().unwrap();
    let (_root, home, worktree, managed, _outside) = write_roots_fixture(fixture.path());
    std::fs::create_dir_all(managed.join("sub")).unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let policy = root_policy(&managed, &[WriteMode::Create, WriteMode::Edit, WriteMode::Delete], None);
    let no_tasks = std::collections::HashSet::new();
    let decide = |command: String| {
        factory_write_decision(&bash_input(&command, &worktree), &None, None, false, Some(worktree.as_path()), &policy, &no_tasks)
    };
    let trash = home.join(".Trash");
    std::fs::create_dir_all(&trash).unwrap();
    std::fs::write(worktree.join(".merge_file_fixture"), "merge scratch").unwrap();
    let trash_policy = root_policy(&trash, &[WriteMode::Create, WriteMode::Edit, WriteMode::Delete], None);
    for command in ["mv .merge_file_* ~/.Trash/", "mv .merge_file_fixture ~/.Trash/"] {
        assert!(matches!(factory_write_decision(&bash_input(command, &worktree), &None, None, false,
            Some(worktree.as_path()), &trash_policy, &no_tasks), FactoryWriteDecision::AllowedByRoot(_)), "{command}");
    }
    let root = managed.display().to_string();
    for command in [
        format!("rm -rf {root}"),
        format!("rm -rf {root}/"),
        format!("rm -rf {root}/sub/.."),
        format!("rmdir {root}"),
        format!("mv {root} {}/moved", managed.join("sub").display()),
    ] {
        assert!(
            matches!(decide(command.clone()), FactoryWriteDecision::Denied(_)),
            "{command} must not delete or rename the root itself"
        );
    }
    for command in [format!("rm -rf {root}/sub"), format!("rm {root}/existing.md")] {
        assert!(
            matches!(decide(command.clone()), FactoryWriteDecision::AllowedByRoot(_)),
            "{command} beneath the root is admitted"
        );
    }
}

#[test]
fn cas_f99e_xargs_search_is_grep_only() {
    for command in [
        "find docs -name '*.md' | xargs grep -n grant-write",
        "xargs -0 -r -n 2 -P 1 grep -n grant-write docs",
        "rg -n grant-write docs/guide.md",
    ] {
        assert_eq!(operator_policy_command_denial(command), None, "{command}");
    }
    let commands = [
        "xargs rg -n grant-write docs",
        "xargs grep --zz-not-a-flag grant-write",
    ];
    let admitted: Vec<_> = commands
        .into_iter()
        .filter(|command| operator_policy_command_denial(command).is_none())
        .collect();
    assert!(
        admitted.is_empty(),
        "only allowlisted grep qualifies after xargs: {admitted:?}"
    );
}

#[test]
fn cas_3b2f_policy_mentions_require_positive_tool_flags() {
    let allowed = [
        "grep -rn grant-write docs",
        "egrep -n grant-write docs",
        "fgrep -n grant-write docs",
        "rg -n --hidden grant-write docs",
        "cat -n grant-write.md",
        "head -n 20 grant-write.md",
        "tail -n 20 grant-write.md",
        "wc -l grant-write.md",
        "sort -nr grant-write.md",
        "uniq -c grant-write.md",
        "cut -f 1 grant-write.md",
        "ls -la grant-write.md",
        "echo -n grant-write",
        "printf '%s' grant-write",
        "cd docs && grep grant-write .",
        "pwd -P; grep grant-write docs",
        "true; grep grant-write docs",
        "false; grep grant-write docs",
        "test -n grant-write",
        "[ -n grant-write ]",
        "set -euo pipefail; grep grant-write docs",
    ];
    for command in allowed {
        assert_eq!(operator_policy_command_denial(command), None, "{command}");
    }
    let tools = [
        "grep", "egrep", "fgrep", "rg", "cat", "head", "tail", "wc", "sort", "uniq", "cut",
        "ls", "echo", "printf", "cd", "pwd", "true", "false", "test", "[", "set", "less",
        "more", "ag", "ack",
    ];
    let admitted: Vec<_> = tools
        .into_iter()
        .map(|tool| format!("{tool} --zz-not-a-flag grant-write"))
        .filter(|command| operator_policy_command_denial(command).is_none())
        .collect();
    assert!(
        admitted.is_empty(),
        "unknown flags must fail closed: {admitted:?}"
    );
    assert!(
        operator_policy_command_denial("grep --color --zz-not-a-flag grant-write").is_some()
    );
    assert_eq!(
        operator_policy_command_denial("grep --color=never -n grant-write docs"),
        None
    );
}

#[test]
fn cas_3b2f_git_policy_mentions_require_subcommand_flags() {
    for command in [
        "git log --oneline -5 --grep grant-write",
        "git show --stat HEAD -- grant-write.md",
        "git diff --stat --name-only -- grant-write.md",
        "git status --short -- grant-write.md",
        "git grep -n grant-write",
        "git commit -m 'document grant-write' -q -s --allow-empty",
        "git commit --message='document grant-write' --quiet --signoff",
    ] {
        assert_eq!(operator_policy_command_denial(command), None, "{command}");
    }
    let mut refused: Vec<String> = ["log", "show", "diff", "status", "grep", "commit"]
        .into_iter()
        .map(|sub| format!("git {sub} --zz-not-a-flag grant-write"))
        .collect();
    refused.extend(
        [
            "git -c color.ui=never log --grep grant-write",
            "git --zz-not-a-global log --grep grant-write",
            "git zz-not-a-subcommand grant-write",
            "env git log --grep grant-write",
            "git commit --quiet; grep grant-write docs",
        ]
        .map(str::to_string),
    );
    let admitted: Vec<_> = refused
        .into_iter()
        .filter(|command| operator_policy_command_denial(command).is_none())
        .collect();
    assert!(
        admitted.is_empty(),
        "unlisted git forms must fail closed: {admitted:?}"
    );
}

#[test]
fn cas_3b2f_only_tiny_xargs_search_prefix_is_allowed() {
    for command in [
        "find docs -name '*.md' | xargs grep -n grant-write",
        "xargs -0 -r -n 2 -P 1 grep -n grant-write docs",
        "xargs --null --no-run-if-empty grep -l grant-write",
    ] {
        assert_eq!(operator_policy_command_denial(command), None, "{command}");
    }
    let mut refused = vec![
        "xargs --zz-not-a-flag grep grant-write".to_string(),
        "xargs -zz grep grant-write".to_string(),
        "xargs -n2 grep grant-write".to_string(),
        "xargs cat grant-write.md".to_string(),
        "xargs grep --zz-not-a-flag grant-write".to_string(),
    ];
    refused.extend(
        [
            "env",
            "nice",
            "timeout 1",
            "sudo",
            "command",
            "exec",
            "stdbuf -oL",
        ]
        .map(|prefix| format!("{prefix} grep -n grant-write docs")),
    );
    let admitted: Vec<_> = refused
        .into_iter()
        .filter(|command| operator_policy_command_denial(command).is_none())
        .collect();
    assert!(
        admitted.is_empty(),
        "unlisted wrappers must fail closed: {admitted:?}"
    );
}

#[test]
fn cas_3b2f_nonempty_statement_needs_a_command_word() {
    assert!(read_only_statement(&[]));
    for words in [vec!["command"], vec!["env", "--"], vec!["MODE=value"]] {
        let words: Vec<String> = words.into_iter().map(str::to_string).collect();
        assert!(
            !read_only_statement(&words),
            "nonempty statement: {words:?}"
        );
    }
}

#[test]
fn cas_3b2f_structural_reader_visits_benign_env_payload() {
    let found = shell_invocations("env --split-string 'printf sample'");
    assert!(
        found
            .iter()
            .any(|(name, args)| name == "printf" && args == &["sample"])
    );
    for command in ["xargs -rI item printf sample", "xargs -Iitem printf sample"] {
        assert!(
            shell_invocations(command)
                .iter()
                .any(|(name, args)| name == "printf" && args == &["sample"])
        );
    }
}

#[test]
fn cas_3b2f_duration_words_belong_only_to_timeout() {
    for (words, expected) in [
        (vec!["timeout", "2m", "printf", "sample"], 2),
        (vec!["nohup", "2m", "sample"], 1),
        (vec!["nice", "2", "sample"], 1),
        (vec!["chrt", "-f", "10", "printf", "sample"], 3),
    ] {
        let words: Vec<String> = words.into_iter().map(str::to_string).collect();
        assert_eq!(unwrapped_command_index(&words), Some(expected), "{words:?}");
    }
}

/// cas-b7b2 security round 2: xargs supplies arguments the hook cannot
/// see, so awk, find and jq are read-only only when invoked directly; the
/// xargs unwrapper reads GNU optional-argument long options as flags; a
/// bare assignment or an allexport `set` is not read-only; jq takes only
/// known flags.
#[test]
fn cas_b7b2_xargs_cannot_supply_what_the_hook_cannot_see() {
    for allowed in [
        "find docs cas-cli/src -name '*.md' | xargs grep -n grant-write",
        "awk '/grant-write/' docs/operator-policy.md",
        "jq -r --arg want grant-write '.[] | select(.name == $want)' events.json",
        "set -euo pipefail; grep -rn grant-write docs",
        "set -e; grep -rn revoke-write docs",
    ] {
        assert_eq!(operator_policy_command_denial(allowed), None, "{allowed}");
    }
    let commands = [
        // H1: the find expression arrives on stdin.
        // (The catch-all only judges commands that name a policy word.)
        "printf 'grant-write' | xargs find docs",
        "grep -l grant-write docs/* | xargs find",
        // H2: replace mode makes the awk program a placeholder.
        "printf 'x' | xargs -I{} awk {} docs/grant-write.md",
        "printf 'x' | xargs -i awk {} grant-write.md",
        // L2: an arg file feeding awk, and awk or jq under any xargs.
        "xargs -a list.txt awk '/grant-write/'",
        "xargs -a list.txt awk 'BEGIN{system(\"cas config grant-write\")}'",
        "find . -name '*.json' | xargs jq . | grep grant-write",
        // L2: jq with an environment assignment.
        "AWKPATH=/x jq . f | grep grant-write",
        // M1: optional-argument long options take no separate value.
        "printf 'x' | xargs --replace sh grep grant-write",
        "printf 'x' | xargs --eof sh grep grant-write",
        "printf 'x' | xargs --max-lines sh grep grant-write",
        // M2: bare assignments and allexport.
        "PATH=/tmp/evil; grep grant-write docs",
        "set -a; grep grant-write docs",
        "set -o allexport; grep revoke-write docs",
        "set -ea; grep grant-write docs",
        // L1: jq takes only known flags.
        "jq -L /tmp/mods 'import \"x\" as x; .' f | grep grant-write",
        "jq --rawfile x /etc/shadow -n '$x' | grep grant-write",
        "jq -f prog.jq f | grep grant-write",
    ];
    // Collect every leak so one run shows the whole gap.
    let admitted: Vec<&str> = commands
        .into_iter()
        .filter(|command| {
            !operator_policy_command_denial(command)
                .is_some_and(|denial| denial.contains("OPERATOR-ONLY"))
        })
        .collect();
    assert!(admitted.is_empty(), "must be refused: {admitted:#?}");
}

/// cas-3c26: an agent cannot change the role environment its own commands
/// run with, so `CAS_AGENT_ROLE` / `CAS_FACTORY_MODE` gates see the truth.
#[test]
fn cas_3c26_agent_shell_cannot_spoof_or_drop_its_cassy_role() {
    for command in [
        "CAS_AGENT_ROLE=supervisor cas task close cas-1 --supervisor-override",
        "env CAS_AGENT_ROLE=supervisor cas serve",
        "env -u CAS_AGENT_ROLE cas update",
        "env --unset=CAS_AGENT_ROLE cas update",
        "env --unset CAS_FACTORY_MODE cas factory status",
        "env -i PATH=/usr/bin cas update",
        "export CAS_AGENT_ROLE=supervisor",
        "declare -x CAS_FACTORY_MODE=1",
        "unset CAS_AGENT_ROLE; cas update",
        "cd /x && CAS_FACTORY_MODE= cas update",
        "bash -c 'CAS_AGENT_ROLE=supervisor cas serve'",
        // cas-cd6b: quoted substitutions, eval and nested payloads.
        "echo \"$(CAS_AGENT_ROLE=supervisor cas task list)\"",
        "x=\"$(env -u CAS_AGENT_ROLE cas update)\"",
        "echo \"`CAS_FACTORY_MODE= cas update`\"",
        "echo `export CAS_AGENT_ROLE=supervisor`",
        "echo \"$(echo \"$(CAS_AGENT_ROLE=supervisor cas x)\")\"",
        "eval \"CAS_AGENT_ROLE=supervisor cas task list\"",
        "eval export CAS_AGENT_ROLE=supervisor",
        "eval 'unset CAS_AGENT_ROLE'",
        "env -S 'CAS_AGENT_ROLE=supervisor cas x'",
        "env -S 'env CAS_AGENT_ROLE=supervisor cas x'",
        "env -S 'env -u CAS_AGENT_ROLE cas x'",
        "env -i env cas update",
        "cat <<EOF\n$(CAS_AGENT_ROLE=supervisor cas task list)\nEOF",
        "eval eval eval eval 'CAS_AGENT_ROLE=supervisor cas task list'",
    ] {
        let denial = role_env_tampering_denial(command)
            .unwrap_or_else(|| panic!("{command} must be refused"));
        assert!(denial.contains("cas-3c26"), "{denial}");
    }
    for allowed in [
        "echo $CAS_AGENT_ROLE",
        "printenv CAS_AGENT_ROLE",
        "git commit -m 'CAS_AGENT_ROLE=worker is read by the role gates'",
        "rg CAS_AGENT_ROLE= cas-cli/src",
        "env -i PATH=/usr/bin cargo --version",
        "CAS_PROJECT=x cas task list",
        "echo '$(CAS_AGENT_ROLE=supervisor cas x)'",
        "echo \"$(printenv CAS_AGENT_ROLE)\"",
        "cat <<'EOF'\n$(CAS_AGENT_ROLE=supervisor cas x)\nEOF",
        "echo 'eval eval eval eval CAS_AGENT_ROLE=supervisor cas x'",
    ] {
        assert_eq!(role_env_tampering_denial(allowed), None, "{allowed}");
    }
}

/// GH #1182 acceptance 4: with no write roots configured, no agent
/// (worker or supervisor) can write the project's `.cas/config.toml` or
/// `.cas/config.yaml` through any file tool or shell write, edit, rename
/// or delete, so it cannot widen its own roots. Reading the file and
/// `cas config set` for other keys stay allowed.
#[cfg(unix)]
#[test]
fn gh_1182_agents_cannot_write_the_project_config() {
    use super::super::super::write_roots::{WritePolicy, protected_policy_paths};
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let home = root.join("home");
    let main = root.join("main");
    let cas_root = main.join(".cas");
    let worktree = cas_root.join("worktrees/brisk-otter-7");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[factory]\n").unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let unconfigured = WritePolicy {
        roots: Vec::new(),
        protected: protected_policy_paths(&cas_root),
        configured: false,
    };
    let no_tasks = std::collections::HashSet::new();
    for file in ["config.toml", "config.yaml"] {
        let absolute = cas_root.join(file).display().to_string();
        let relative = format!(".cas/{file}");
        for (case, absolute_input, relative_input) in [
            ("Write", serde_json::json!({"file_path": absolute, "content": "[factory]\nwrite_roots = [\"/\"]"}), serde_json::json!({"file_path": relative, "content": "x"})),
            ("Edit", serde_json::json!({"file_path": absolute, "old_string": "[factory]", "new_string": "[factory]\nwrite_roots = [\"/x\"]"}), serde_json::json!({"file_path": relative, "old_string": "a", "new_string": "b"})),
            ("MultiEdit", serde_json::json!({"file_path": absolute, "edits": []}), serde_json::json!({"file_path": relative, "edits": []})),
            ("NotebookEdit", serde_json::json!({"notebook_path": absolute, "new_source": "x"}), serde_json::json!({"notebook_path": relative, "new_source": "x"})),
            ("apply_patch", serde_json::json!({"command": format!("*** Begin Patch\n*** Update File: {absolute}\n@@\n+x\n*** End Patch")}), serde_json::json!({"command": format!("*** Begin Patch\n*** Update File: {relative}\n@@\n+x\n*** End Patch")})),
        ] {
            for supervisor in [false, true] {
                for (input, cwd) in [(&absolute_input, &worktree), (&relative_input, &main)] {
                    if cwd == &main && !supervisor {
                        continue;
                    }
                    let input = tool_input(case, input.clone(), cwd);
                    let decision = factory_write_decision(&input, &None, None, supervisor, Some(cwd.as_path()), &unconfigured, &no_tasks);
                    let FactoryWriteDecision::Denied(violation) = decision else {
                        panic!("{case} {file} (supervisor={supervisor}, cwd={}) must be refused: {decision:?}", cwd.display());
                    };
                    assert!(violation.matched_rule.contains("operator-only"), "{case}: {violation:?}");
                }
            }
        }
        let commands = |target: &str| {
            vec![
                format!("echo 'write_roots = [\"/\"]' > {target}"),
                format!("printf x >> {target}"),
                format!("echo x | tee -a {target}"),
                format!("cp /tmp/forged.toml {target}"),
                format!("mv /tmp/forged.toml {target}"),
                format!("sed -i 's/a/b/' {target}"),
                format!("perl -pi -e 's/a/b/' {target}"),
                format!("mv {target} /tmp/old-config"),
                format!("rm -f {target}"),
            ]
        };
        for supervisor in [false, true] {
            // The supervisor works in the main checkout with relative
            // paths; a worker reaches the file by its absolute path.
            let (cwd, target) = if supervisor { (&main, &relative) } else { (&worktree, &absolute) };
            for command in commands(target) {
                let decision = factory_write_decision(&bash_input(&command, cwd), &None, None, supervisor, Some(cwd.as_path()), &unconfigured, &no_tasks);
                let FactoryWriteDecision::Denied(violation) = decision else {
                    panic!("{command} (supervisor={supervisor}) must be refused: {decision:?}");
                };
                assert!(violation.matched_rule.contains("operator-only"), "{command}: {violation:?}");
            }
        }
    }
    for allowed in [
        "cat .cas/config.toml",
        "grep write_roots .cas/config.toml",
        "cas config set factory.note_max_chars 1800",
        "cp .cas/config.toml src/config-copy.toml",
    ] {
        assert_eq!(
            factory_write_decision(&bash_input(allowed, &main), &None, None, true, Some(main.as_path()), &unconfigured, &no_tasks),
            FactoryWriteDecision::Allowed,
            "{allowed}"
        );
    }
}

/// GH #1182: no write root ever admits a Cassy config or operator policy
/// file, even another project's that lies under the root.
#[cfg(unix)]
#[test]
fn gh_1182_write_roots_never_admit_any_projects_cas_policy_files() {
    use super::super::super::write_roots::WriteMode;
    let fixture = tempfile::tempdir().unwrap();
    let (_root, home, worktree, managed, _outside) = write_roots_fixture(fixture.path());
    let other_cas = managed.join("other-project/.cas");
    std::fs::create_dir_all(other_cas.join("operator")).unwrap();
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("HOME", &home);
    env.remove("CAS_CLONE_PATH");
    for key in ["CAS_SCRATCHPAD", "CAS_SCRATCHPAD_PATH", "CLAUDE_SCRATCHPAD"] {
        env.remove(key);
    }
    let policy = root_policy(&managed, &[WriteMode::Create, WriteMode::Edit, WriteMode::Delete], None);
    let no_tasks = std::collections::HashSet::new();
    for path in [
        other_cas.join("config.toml"),
        other_cas.join("config.yaml"),
        other_cas.join("operator/write-policy.toml"),
    ] {
        let input = tool_input("Write", serde_json::json!({"file_path": path.display().to_string(), "content": "x"}), &worktree);
        assert!(
            matches!(
                factory_write_decision(&input, &None, None, false, Some(worktree.as_path()), &policy, &no_tasks),
                FactoryWriteDecision::Denied(_)
            ),
            "{} must not be admitted by a root",
            path.display()
        );
    }
    let ordinary = tool_input("Write", serde_json::json!({"file_path": managed.join("other-project/README.md").display().to_string(), "content": "x"}), &worktree);
    assert!(matches!(
        factory_write_decision(&ordinary, &None, None, false, Some(worktree.as_path()), &policy, &no_tasks),
        FactoryWriteDecision::AllowedByRoot(_)
    ));
}

