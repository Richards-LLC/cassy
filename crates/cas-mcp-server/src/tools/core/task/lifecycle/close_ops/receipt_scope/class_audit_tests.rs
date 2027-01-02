use super::*;

/// cas-6803: an uncertain crate with a recorded class_audit prescribes
/// `--all-targets` for the crate scope and `--test h` for the class, never
/// letting the widened receipt or a wrong-target receipt clear the class.
#[test]
fn uncertain_crate_class_audit_prescribes_both_and_requires_target_match_cas_6803() {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let repo = root.join("worktrees/uncertain-class");
    std::fs::create_dir_all(repo.join("src/fixtures")).unwrap();
    std::fs::create_dir_all(repo.join("tests")).unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").current_dir(&repo)
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nautotests = false\n[[test]]\nname = \"h\"\npath = \"tests/h.rs\"\n",
    ).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "mod uncertain;\n").unwrap();
    std::fs::write(repo.join("src/uncertain.rs"), "#[path = \"fixtures/a.rs\"] mod nested;\n").unwrap();
    std::fs::write(repo.join("src/fixtures/a.rs"), "#[test] fn opaque() {}\n").unwrap();
    std::fs::write(repo.join("tests/h.rs"), "#[test] fn class_case() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/remotes/origin/main", &base]);
    std::fs::write(repo.join("src/uncertain.rs"), "#[path = \"fixtures/\\u{0061}.rs\"] mod nested;\n").unwrap();
    git(&["commit", "-qam", "uncertain change"]);
    let head = git(&["rev-parse", "HEAD"]);
    let changed = vec!["src/uncertain.rs".to_string()];

    let mut task = Task::new("cas-6803-rec".into(), "uncertain class recovery".into());
    task.notes = "[2026-12-24 10:00] ✅ DECISION no changelog: fixture".into();
    let store = crate::store::open_task_store(&root).unwrap();
    store.add(&task).unwrap();
    store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": "test(class_)"})).unwrap();

    let widened_sel = crate::factory_worker_check::Selection::Test {
        package: "fixture".into(),
        target: crate::factory_worker_check::TestTarget::AllTargets,
        filter: None,
        workspace: None,
    };
    let parse_prescribed = |text: &str| {
        let (_, after) = text.split_once("cas factory worker-check ").expect("prescribed command");
        let (_, rest) = after.split_once(" -- ").expect("runner separator");
        let end = ["`", ". ", "; "].iter().filter_map(|sep| rest.find(sep)).min().unwrap_or(rest.len());
        let args: Vec<String> = rest[..end]
            .split_whitespace()
            .map(|part| part.trim_matches('\'').to_owned())
            .collect();
        crate::factory_worker_check::Selection::parse(&args).expect("prescribed command must parse")
    };

    let refusals = park_refusals(&root, &repo, &task, &changed, &head, "main", None);
    let widen_refusal = refusals.iter().find(|r| r.contains("FOCUSED PROOF REQUIRED")).expect("widened refusal");
    assert_eq!(parse_prescribed(widen_refusal), widened_sel);
    let class_refusal = refusals.iter().find(|r| r.contains("CLASS_AUDIT_REQUIRED")).expect("class refusal");
    assert_eq!(
        parse_prescribed(class_refusal),
        crate::factory_worker_check::Selection::Test {
            package: "fixture".into(),
            target: crate::factory_worker_check::TestTarget::Test("h".into()),
            filter: Some("test(class_)".into()),
            workspace: None,
        }
    );

    // A widened whole-crate receipt clears the crate scope but never satisfies class_audit.
    let canonical = repo.canonicalize().unwrap();
    let path = crate::factory_worker_check::selection_receipt_path(&root, &canonical, &head, &widened_sel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let record = crate::factory_worker_check::CheckReceipt {
        head: head.clone(),
        repo: canonical,
        packages: vec!["fixture".into()],
        workspace: None,
        no_default_features: false,
        target: None,
        ran: None,
        batch: None,
        test: Some(crate::factory_worker_check::TestReceipt {
            filter: String::new(),
            harness: None,
            count: 2,
            workspace: None,
            ran: Some(widened_sel),
            requested: None,
            stability: None,
            widened: Some(crate::factory_worker_check::widened::Proof {
                runner: "nextest".into(),
                scope: crate::factory_worker_check::widened::Scope::Crate("fixture".into()),
                reason: "widened:unclassified-rust-input".into(),
                configs: Default::default(), inherited: 0,
            }),
            selected_log: None,
            host_path_opt_out: None,
            supervisor_recorded: None,
            batch: None,
        }),
    };
    std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    let after_widen = park_refusals(&root, &repo, &task, &changed, &head, "main", None);
    assert!(!after_widen.iter().any(|r| r.contains("FOCUSED PROOF REQUIRED")), "{after_widen:?}");
    assert!(after_widen.iter().any(|r| r.contains("CLASS_AUDIT_REQUIRED")), "{after_widen:?}");

    // A --lib receipt matching the filter text still cannot satisfy --test h.
    crate::factory_worker_check::record_passing_test_for_tests(&root, &repo, &head, "fixture", "test(class_)");
    let after_lib = park_refusals(&root, &repo, &task, &changed, &head, "main", None);
    assert!(after_lib.iter().any(|r| r.contains("CLASS_AUDIT_REQUIRED")), "{after_lib:?}");

    // The prescribed --test h receipt clears the gate while the widened receipt stays valid.
    crate::factory_worker_check::record_passing_harness_test_for_tests(
        &root, &repo, &head, "fixture", Some("h"), "test(class_)",
    );
    let after_class = park_refusals(&root, &repo, &task, &changed, &head, "main", None);
    assert!(after_class.is_empty(), "{after_class:?}");
}

/// cas-6803: in a multi-crate workspace, a touched crate's --lib or --test
/// receipt never shadows an untouched workspace crate's target, non-member
/// vendored crates are ignored, and target discovery errors fail closed.
#[test]
fn multi_crate_class_audit_prevents_shadowing_and_fails_closed_cas_6803() {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let repo = root.join("worktrees/multi-crate-class");
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").current_dir(&repo)
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    for (path, body) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
        ("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.1.0\"\n"),
        ("crates/core/src/lib.rs", "pub fn f() {}\n#[test] fn class_case() {}\n#[test] fn shared_a() {}\nmod nested { #[test] fn colon_case() {} }\n"),
        ("crates/core/tests/h2.rs", "#[test] fn harness_only() {}\n"),
        ("crates/app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\n"),
        ("crates/app/src/lib.rs", "pub fn g() {}\n"),
        ("crates/app/tests/h.rs", "#[test] fn class_case() {}\n#[test] fn shared_a() {}\n#[test] fn app_b() {}\nmod nested { #[test] fn colon_case() {} }\n"),
        ("crates/app/tests/h1.rs", "#[test] fn harness_only() {}\n"),
        ("vendor/dep/Cargo.toml", "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n"),
        ("vendor/dep/src/lib.rs", "#[test] fn class_case() {}\n"),
    ] {
        let full = repo.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, body).unwrap();
    }
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/remotes/origin/main", &base]);
    std::fs::write(
        repo.join("crates/core/src/lib.rs"),
        "pub fn f() { let _ = 1; }\n#[test] fn class_case() {}\n#[test] fn shared_a() {}\nmod nested { #[test] fn colon_case() {} }\n",
    ).unwrap();
    git(&["commit", "-qam", "touch core only"]);
    let head = git(&["rev-parse", "HEAD"]);
    let changed = vec!["crates/core/src/lib.rs".to_string()];

    let mut task = Task::new("cas-6803-multi".into(), "multi-crate class audit".into());
    task.notes = "[2026-12-24 10:00] ✅ DECISION no changelog: fixture".into();
    let store = crate::store::open_task_store(&root).unwrap();
    store.add(&task).unwrap();

    let parse_prescribed = |text: &str| {
        let (_, after) = text.split_once("cas factory worker-check ").expect("prescribed command");
        let (_, rest) = after.split_once(" -- ").expect("runner separator");
        let end = ["`", ". ", "; "].iter().filter_map(|sep| rest.find(sep)).min().unwrap_or(rest.len());
        let args: Vec<String> = rest[..end]
            .split_whitespace()
            .map(|part| part.trim_matches('\'').to_owned())
            .collect();
        crate::factory_worker_check::Selection::parse(&args).expect("prescribed command must parse")
    };

    // 1. Touched core --lib matching filter text cannot shadow untouched app --test h,
    // and non-workspace vendor/dep is never prescribed.
    store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": "test(class_)"})).unwrap();
    crate::factory_worker_check::record_passing_test_for_tests(&root, &repo, &head, "core", "test(class_)");
    let refusals = park_refusals(&root, &repo, &task, &changed, &head, "main", None);
    let class_refusal = refusals.iter().find(|r| r.contains("CLASS_AUDIT_REQUIRED")).expect("app --test h uncovered");
    assert_eq!(
        parse_prescribed(class_refusal),
        crate::factory_worker_check::Selection::Test {
            package: "app".into(),
            target: crate::factory_worker_check::TestTarget::Test("h".into()),
            filter: Some("test(class_)".into()),
            workspace: None,
        }
    );
    crate::factory_worker_check::record_passing_harness_test_for_tests(&root, &repo, &head, "app", Some("h"), "test(class_)");
    assert!(!park_refusals(&root, &repo, &task, &changed, &head, "main", None)
        .iter().any(|r| r.contains("CLASS_AUDIT_REQUIRED")));

    // 2. Sibling 3a (multi-operand partial shadowing): test(shared_a) matched in
    // touched core --lib is NOT dropped from untouched app --test h's obligations.
    store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": "test(shared_a) | test(app_b)"})).unwrap();
    crate::factory_worker_check::record_passing_test_for_tests(&root, &repo, &head, "core", "test(shared_a)");
    crate::factory_worker_check::record_passing_harness_test_for_tests(&root, &repo, &head, "app", Some("h"), "test(app_b)");
    let refusals = park_refusals(&root, &repo, &task, &changed, &head, "main", None);
    let class_refusal = refusals.iter().find(|r| r.contains("CLASS_AUDIT_REQUIRED")).expect("shared_a on app --test h uncovered");
    assert_eq!(
        parse_prescribed(class_refusal),
        crate::factory_worker_check::Selection::Test {
            package: "app".into(),
            target: crate::factory_worker_check::TestTarget::Test("h".into()),
            filter: Some("test(shared_a)".into()),
            workspace: None,
        }
    );
    crate::factory_worker_check::record_passing_harness_test_for_tests(&root, &repo, &head, "app", Some("h"), "test(shared_a) | test(app_b)");
    assert!(!park_refusals(&root, &repo, &task, &changed, &head, "main", None)
        .iter().any(|r| r.contains("CLASS_AUDIT_REQUIRED")));

    // 3. Sibling 4a: touched core --test h2 cannot shadow untouched app --test h1.
    store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": "test(harness_only)"})).unwrap();
    crate::factory_worker_check::record_passing_harness_test_for_tests(&root, &repo, &head, "core", Some("h2"), "test(harness_only)");
    let refusals = park_refusals(&root, &repo, &task, &changed, &head, "main", None);
    let class_refusal = refusals.iter().find(|r| r.contains("CLASS_AUDIT_REQUIRED")).expect("app --test h1 uncovered");
    assert_eq!(
        parse_prescribed(class_refusal),
        crate::factory_worker_check::Selection::Test {
            package: "app".into(),
            target: crate::factory_worker_check::TestTarget::Test("h1".into()),
            filter: Some("test(harness_only)".into()),
            workspace: None,
        }
    );
    crate::factory_worker_check::record_passing_harness_test_for_tests(&root, &repo, &head, "app", Some("h1"), "test(harness_only)");
    assert!(!park_refusals(&root, &repo, &task, &changed, &head, "main", None)
        .iter().any(|r| r.contains("CLASS_AUDIT_REQUIRED")));

    // 4. Single-colon substring operand still discovers untouched app --test h.
    store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": "test(nested:)"})).unwrap();
    crate::factory_worker_check::record_passing_test_for_tests(&root, &repo, &head, "core", "test(nested:)");
    let refusals = park_refusals(&root, &repo, &task, &changed, &head, "main", None);
    let class_refusal = refusals.iter().find(|r| r.contains("CLASS_AUDIT_REQUIRED")).expect("single-colon operand on app --test h uncovered");
    assert_eq!(
        parse_prescribed(class_refusal),
        crate::factory_worker_check::Selection::Test {
            package: "app".into(),
            target: crate::factory_worker_check::TestTarget::Test("h".into()),
            filter: Some("test(nested:)".into()),
            workspace: None,
        }
    );

    // 5. Target discovery error (malformed Cargo.toml or unreadable commit) fails
    // closed instead of degrading to filter-text-only matching.
    store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": "test(class_)"})).unwrap();
    std::fs::write(repo.join("crates/app/Cargo.toml"), "[package\nbroken = [\n").unwrap();
    git(&["commit", "-qam", "malformed app manifest"]);
    let bad_head = git(&["rev-parse", "HEAD"]);
    crate::factory_worker_check::record_passing_test_for_tests(&root, &repo, &bad_head, "core", "test(class_)");
    let refusals = park_refusals(&root, &repo, &task, &changed, &bad_head, "main", None);
    assert!(
        refusals.iter().any(|r| r.contains("CLASS_AUDIT_TARGET_DISCOVERY_FAILED")),
        "malformed manifest must fail closed, not degrade to filter-text matching: {refusals:?}"
    );
    let missing_head = "0".repeat(40);
    crate::factory_worker_check::record_passing_test_for_tests(&root, &repo, &missing_head, "core", "test(class_)");
    let missing_refusals = park_refusals(&root, &repo, &task, &changed, &missing_head, "main", None);
    assert!(
        missing_refusals.iter().any(|r| r.contains("CLASS_AUDIT_TARGET_DISCOVERY_FAILED")),
        "unreadable git tree must fail closed: {missing_refusals:?}"
    );
}

/// cas-6803: full workspace inventory without source-text prefiltering
/// discovers cross-crate `#[path]` and `include!` targets, root packages
/// with workspace members, touched nested/excluded crates (including via
/// Cargo.toml), and multi-root siblings without pulling in unrelated vendor
/// crates. Lib-only receipts fail and matching target receipts clear.
#[test]
fn class_audit_covers_cross_crate_includes_root_members_and_touched_nested_excluded_cas_6803() {
    use crate::factory_worker_check::{Selection, TestTarget};

    let parse_prescribed_all = |text: &str| -> Vec<Selection> {
        text.split('`')
            .skip(1)
            .step_by(2)
            .filter_map(|cmd| cmd.split_once(" -- ").map(|(_, rest)| rest))
            .map(|rest| {
                let (before_filter, filter) = match rest.split_once(" -E '") {
                    Some((head, tail)) => (head, Some(tail.trim_end_matches('\''))),
                    None => (rest, None),
                };
                let mut args: Vec<String> = before_filter.split_whitespace().map(str::to_owned).collect();
                if let Some(filter) = filter {
                    args.push("-E".into());
                    args.push(filter.to_owned());
                }
                Selection::parse(&args).expect("prescribed command must parse")
            })
            .collect()
    };

    // 1. Cross-crate #[path] and include! sharing a source file owned by a
    // touched lib crate and an untouched crate's integration harnesses
    // (mirroring cas-cli/tests/integration/factory.rs -> crates/cas-runtime).
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let repo = root.join("worktrees/shared-sources");
    let git = |repo: &Path, args: &[&str]| {
        let output = crate::bounded_process::Command::new("git").current_dir(repo)
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let write_tree = |repo: &Path, files: &[(&str, &str)]| {
        for (path, body) in files {
            let full = repo.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, body).unwrap();
        }
    };
    write_tree(&repo, &[
        ("Cargo.toml", "[workspace]\nmembers = [\"cas-cli\", \"crates/*\"]\n"),
        ("crates/cas-runtime/Cargo.toml", "[package]\nname = \"cas-runtime\"\nversion = \"0.1.0\"\n"),
        ("crates/cas-runtime/src/lib.rs", "pub fn f() {}\nmod test_env_guard;\ninclude!(\"shared_inc.rs\");\n"),
        ("crates/cas-runtime/src/test_env_guard.rs", "#[test] fn guard_case() {}\n"),
        ("crates/cas-runtime/src/shared_inc.rs", "#[test] fn inc_case() {}\n"),
        ("cas-cli/Cargo.toml", "[package]\nname = \"cas\"\nversion = \"0.1.0\"\nautotests = false\n[[test]]\nname = \"integration_factory\"\npath = \"tests/integration/factory.rs\"\n[[test]]\nname = \"inc_harness\"\npath = \"tests/inc_harness.rs\"\n"),
        ("cas-cli/src/lib.rs", "pub fn cli() {}\n"),
        ("cas-cli/tests/integration/factory.rs", "#[path = \"../../../crates/cas-runtime/src/test_env_guard.rs\"]\nmod test_env_guard;\n"),
        ("cas-cli/tests/inc_harness.rs", "include!(\"../../crates/cas-runtime/src/shared_inc.rs\");\n"),
        ("vendor/dep/Cargo.toml", "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n"),
        ("vendor/dep/src/lib.rs", "#[test] fn guard_case() {}\n#[test] fn inc_case() {}\n"),
    ]);
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["update-ref", "refs/remotes/origin/main", &base]);
    std::fs::write(
        repo.join("crates/cas-runtime/src/lib.rs"),
        "pub fn f() { let _ = 1; }\nmod test_env_guard;\ninclude!(\"shared_inc.rs\");\n",
    ).unwrap();
    git(&repo, &["commit", "-qam", "touch cas-runtime lib only"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let changed = vec!["crates/cas-runtime/src/lib.rs".to_string()];

    let mut task = Task::new("cas-6803-shared".into(), "shared sources class audit".into());
    task.notes = "[2026-12-24 10:00] ✅ DECISION no changelog: fixture".into();
    let store = crate::store::open_task_store(&root).unwrap();
    store.add(&task).unwrap();

    for (filter, harness) in [
        ("test(guard_case)", "integration_factory"),
        ("test(inc_case)", "inc_harness"),
    ] {
        store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": filter})).unwrap();
        crate::factory_worker_check::record_passing_test_for_tests(&root, &repo, &head, "cas-runtime", filter);
        let refusals = park_refusals(&root, &repo, &task, &changed, &head, "main", None);
        let class_refusal = refusals.iter().find(|r| r.contains("CLASS_AUDIT_REQUIRED"))
            .expect("shared source harness must stay uncovered after lib-only receipt");
        assert_eq!(
            parse_prescribed_all(class_refusal),
            vec![Selection::Test {
                package: "cas".into(),
                target: TestTarget::Test(harness.into()),
                filter: Some(filter.into()),
                workspace: None,
            }]
        );
        crate::factory_worker_check::record_passing_harness_test_for_tests(
            &root, &repo, &head, "cas", Some(harness), filter,
        );
        let after = park_refusals(&root, &repo, &task, &changed, &head, "main", None);
        assert!(after.is_empty(), "matching harness receipt clears {filter}: {after:?}");
    }

    // 2. Root package with workspace members + touched nested crate under an
    // outer [package] + touched excluded crate (via Cargo.toml) + touched
    // excluded crate inside an excluded nested workspace.
    let repo2 = root.join("worktrees/root-and-nested");
    write_tree(&repo2, &[
        ("Cargo.toml", "[package]\nname = \"root-pkg\"\nversion = \"0.1.0\"\n[workspace]\nmembers = [\"crates/member\"]\nexclude = [\"crates/excluded\", \"tools\"]\n"),
        ("src/lib.rs", "pub fn root_fn() {}\n#[test] fn root_and_member() {}\n"),
        ("tests/root_h.rs", "#[test] fn root_and_member() {}\n"),
        ("crates/member/Cargo.toml", "[package]\nname = \"member\"\nversion = \"0.1.0\"\n"),
        ("crates/member/src/lib.rs", "pub fn m() {}\n"),
        ("crates/member/tests/member_h.rs", "#[test] fn root_and_member() {}\n"),
        ("crates/member/nested/Cargo.toml", "[package]\nname = \"nested\"\nversion = \"0.1.0\"\n"),
        ("crates/member/nested/src/lib.rs", "pub fn n() {}\n#[test] fn nested_case() {}\n"),
        ("crates/member/nested/tests/nested_h.rs", "#[test] fn nested_case() {}\n"),
        ("crates/excluded/Cargo.toml", "[package]\nname = \"excluded\"\nversion = \"0.1.0\"\n"),
        ("crates/excluded/src/lib.rs", "pub fn ex() {}\n#[test] fn excluded_case() {}\n"),
        ("crates/excluded/tests/excluded_h.rs", "#[test] fn excluded_case() {}\n"),
        ("tools/Cargo.toml", "[workspace]\nmembers = [\"member\"]\nexclude = [\"excluded\"]\n"),
        ("tools/member/Cargo.toml", "[package]\nname = \"tool-member\"\nversion = \"0.1.0\"\n"),
        ("tools/member/src/lib.rs", "pub fn tm() {}\n"),
        ("tools/member/tests/tool_h.rs", "#[test] fn tool_case() {}\n"),
        ("tools/excluded/Cargo.toml", "[package]\nname = \"tool-excluded\"\nversion = \"0.1.0\"\n"),
        ("tools/excluded/src/lib.rs", "pub fn te() {}\n#[test] fn tool_case() {}\n"),
        ("tools/excluded/tests/tool_ex_h.rs", "#[test] fn tool_case() {}\n"),
        ("vendor/dep/Cargo.toml", "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n"),
        ("vendor/dep/src/lib.rs", "#[test] fn root_and_member() {}\n#[test] fn nested_case() {}\n#[test] fn excluded_case() {}\n#[test] fn tool_case() {}\n"),
    ]);
    git(&repo2, &["init", "-q", "-b", "main"]);
    git(&repo2, &["add", "."]);
    git(&repo2, &["commit", "-qm", "base"]);
    let base2 = git(&repo2, &["rev-parse", "HEAD"]);
    git(&repo2, &["update-ref", "refs/remotes/origin/main", &base2]);
    std::fs::write(repo2.join("src/lib.rs"), "pub fn root_fn() { let _ = 1; }\n#[test] fn root_and_member() {}\n").unwrap();
    std::fs::write(repo2.join("crates/member/nested/src/lib.rs"), "pub fn n() { let _ = 1; }\n#[test] fn nested_case() {}\n").unwrap();
    std::fs::write(repo2.join("crates/excluded/Cargo.toml"), "[package]\nname = \"excluded\"\nversion = \"0.1.0\"\n# touch manifest\n").unwrap();
    std::fs::write(repo2.join("tools/excluded/src/lib.rs"), "pub fn te() { let _ = 1; }\n#[test] fn tool_case() {}\n").unwrap();
    git(&repo2, &["commit", "-qam", "touch root, nested, excluded manifest, and nested-workspace excluded crate"]);
    let head2 = git(&repo2, &["rev-parse", "HEAD"]);
    let changed2 = vec![
        "src/lib.rs".to_string(),
        "crates/member/nested/src/lib.rs".to_string(),
        "crates/excluded/Cargo.toml".to_string(),
        "tools/excluded/src/lib.rs".to_string(),
    ];

    // 2a. Root package with members: root-pkg --lib alone leaves root_h and member_h uncovered.
    store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": "test(root_and_member)"})).unwrap();
    crate::factory_worker_check::record_passing_test_for_tests(&root, &repo2, &head2, "root-pkg", "test(root_and_member)");
    let refusals = park_refusals(&root, &repo2, &task, &changed2, &head2, "main", None);
    let class_refusal = refusals.iter().find(|r| r.contains("CLASS_AUDIT_REQUIRED")).expect("root_h and member_h uncovered");
    assert_eq!(
        parse_prescribed_all(class_refusal),
        vec![
            Selection::Test {
                package: "member".into(),
                target: TestTarget::Test("member_h".into()),
                filter: Some("test(root_and_member)".into()),
                workspace: None,
            },
            Selection::Test {
                package: "root-pkg".into(),
                target: TestTarget::Test("root_h".into()),
                filter: Some("test(root_and_member)".into()),
                workspace: None,
            },
        ]
    );
    crate::factory_worker_check::record_passing_harness_test_for_tests(
        &root, &repo2, &head2, "root-pkg", Some("root_h"), "test(root_and_member)",
    );
    crate::factory_worker_check::record_passing_harness_test_for_tests(
        &root, &repo2, &head2, "member", Some("member_h"), "test(root_and_member)",
    );
    let after_root = park_refusals(&root, &repo2, &task, &changed2, &head2, "main", None);
    assert!(after_root.is_empty(), "root + member receipts clear: {after_root:?}");

    // 2b. Touched nested crate under outer [package]: nested --lib alone leaves nested_h uncovered.
    store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": "test(nested_case)"})).unwrap();
    crate::factory_worker_check::record_passing_test_for_tests(&root, &repo2, &head2, "nested", "test(nested_case)");
    let refusals = park_refusals(&root, &repo2, &task, &changed2, &head2, "main", None);
    let class_refusal = refusals.iter().find(|r| r.contains("CLASS_AUDIT_REQUIRED")).expect("nested_h uncovered");
    assert_eq!(
        parse_prescribed_all(class_refusal),
        vec![Selection::Test {
            package: "nested".into(),
            target: TestTarget::Test("nested_h".into()),
            filter: Some("test(nested_case)".into()),
            workspace: None,
        }]
    );
    crate::factory_worker_check::record_passing_harness_test_for_tests(
        &root, &repo2, &head2, "nested", Some("nested_h"), "test(nested_case)",
    );
    let after_nested = park_refusals(&root, &repo2, &task, &changed2, &head2, "main", None);
    assert!(after_nested.is_empty(), "nested harness receipt clears: {after_nested:?}");

    // 2c. Touched excluded crate (touched via Cargo.toml): excluded --lib alone leaves excluded_h uncovered.
    store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": "test(excluded_case)"})).unwrap();
    crate::factory_worker_check::record_passing_test_for_tests(&root, &repo2, &head2, "excluded", "test(excluded_case)");
    let refusals = park_refusals(&root, &repo2, &task, &changed2, &head2, "main", None);
    let class_refusal = refusals.iter().find(|r| r.contains("CLASS_AUDIT_REQUIRED")).expect("excluded_h uncovered");
    assert_eq!(
        parse_prescribed_all(class_refusal),
        vec![Selection::Test {
            package: "excluded".into(),
            target: TestTarget::Test("excluded_h".into()),
            filter: Some("test(excluded_case)".into()),
            workspace: None,
        }]
    );
    crate::factory_worker_check::record_passing_harness_test_for_tests(
        &root, &repo2, &head2, "excluded", Some("excluded_h"), "test(excluded_case)",
    );
    let after_excluded = park_refusals(&root, &repo2, &task, &changed2, &head2, "main", None);
    assert!(after_excluded.is_empty(), "excluded harness receipt clears: {after_excluded:?}");

    // 2d. Touched excluded crate inside an excluded nested workspace:
    // preserves both the touched nearest package (tool-excluded) and the
    // ancestor workspace's sibling member (tool-member).
    store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": "test(tool_case)"})).unwrap();
    crate::factory_worker_check::record_passing_test_for_tests(&root, &repo2, &head2, "tool-excluded", "test(tool_case)");
    let refusals = park_refusals(&root, &repo2, &task, &changed2, &head2, "main", None);
    let class_refusal = refusals.iter().find(|r| r.contains("CLASS_AUDIT_REQUIRED")).expect("tool harnesses uncovered");
    assert_eq!(
        parse_prescribed_all(class_refusal),
        vec![
            Selection::Test {
                package: "tool-excluded".into(),
                target: TestTarget::Test("tool_ex_h".into()),
                filter: Some("test(tool_case)".into()),
                workspace: None,
            },
            Selection::Test {
                package: "tool-member".into(),
                target: TestTarget::Test("tool_h".into()),
                filter: Some("test(tool_case)".into()),
                workspace: None,
            },
        ]
    );
    crate::factory_worker_check::record_passing_harness_test_for_tests(
        &root, &repo2, &head2, "tool-excluded", Some("tool_ex_h"), "test(tool_case)",
    );
    crate::factory_worker_check::record_passing_harness_test_for_tests(
        &root, &repo2, &head2, "tool-member", Some("tool_h"), "test(tool_case)",
    );
    let after_tools = park_refusals(&root, &repo2, &task, &changed2, &head2, "main", None);
    assert!(after_tools.is_empty(), "nested workspace receipts clear: {after_tools:?}");

    // 3. No root Cargo.toml: touching one top-level crate never drops an
    // untouched top-level sibling crate, while unrelated vendor stays out.
    let repo3 = root.join("worktrees/multi-root");
    write_tree(&repo3, &[
        ("svc-a/Cargo.toml", "[package]\nname = \"svc-a\"\nversion = \"0.1.0\"\n"),
        ("svc-a/src/lib.rs", "pub fn a() {}\n#[test] fn shared_rootless() {}\n"),
        ("svc-b/Cargo.toml", "[package]\nname = \"svc-b\"\nversion = \"0.1.0\"\n"),
        ("svc-b/src/lib.rs", "pub fn b() {}\n"),
        ("svc-b/tests/b_h.rs", "#[test] fn shared_rootless() {}\n"),
        ("vendor/dep/Cargo.toml", "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n"),
        ("vendor/dep/src/lib.rs", "#[test] fn shared_rootless() {}\n"),
    ]);
    git(&repo3, &["init", "-q", "-b", "main"]);
    git(&repo3, &["add", "."]);
    git(&repo3, &["commit", "-qm", "base"]);
    let base3 = git(&repo3, &["rev-parse", "HEAD"]);
    git(&repo3, &["update-ref", "refs/remotes/origin/main", &base3]);
    std::fs::write(repo3.join("svc-a/src/lib.rs"), "pub fn a() { let _ = 1; }\n#[test] fn shared_rootless() {}\n").unwrap();
    git(&repo3, &["commit", "-qam", "touch svc-a only"]);
    let head3 = git(&repo3, &["rev-parse", "HEAD"]);
    let changed3 = vec!["svc-a/src/lib.rs".to_string()];
    store.patch_execution_state(&task.id, &serde_json::json!({"class_audit": "test(shared_rootless)"})).unwrap();
    crate::factory_worker_check::record_passing_test_for_tests(&root, &repo3, &head3, "svc-a", "test(shared_rootless)");
    let refusals = park_refusals(&root, &repo3, &task, &changed3, &head3, "main", None);
    let class_refusal = refusals.iter().find(|r| r.contains("CLASS_AUDIT_REQUIRED")).expect("svc-b --test b_h uncovered");
    assert_eq!(
        parse_prescribed_all(class_refusal),
        vec![Selection::Test {
            package: "svc-b".into(),
            target: TestTarget::Test("b_h".into()),
            filter: Some("test(shared_rootless)".into()),
            workspace: None,
        }]
    );
    crate::factory_worker_check::record_passing_harness_test_for_tests(
        &root, &repo3, &head3, "svc-b", Some("b_h"), "test(shared_rootless)",
    );
    let after_multi_root = park_refusals(&root, &repo3, &task, &changed3, &head3, "main", None);
    assert!(after_multi_root.is_empty(), "sibling top-level harness receipt clears: {after_multi_root:?}");
}
