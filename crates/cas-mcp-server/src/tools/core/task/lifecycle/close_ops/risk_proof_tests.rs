use super::*;

#[test]
fn no_code_delivery_rejection_names_methodology_repair_cas_1b74() {
    let error = no_code_close_proof("cas-delivered", Some("no-code"), Some("artifact:report"), true)
        .expect_err("code must never close using a no-code declaration");
}

/// cas-2664: a supervisor closing an epic child whose delivery is merged
/// defers build proofs to the epic's assembly, like a worker close.
#[test]
fn merged_epic_child_close_defers_build_proofs_cas_2664() {
    assert_eq!(close_build_proofs(false, false, true, false), BuildProofs::DeferredToAssembly);
    assert_eq!(close_build_proofs(true, false, false, false), BuildProofs::DeferredToAssembly);
    assert_eq!(close_build_proofs(false, true, false, false), BuildProofs::DeferredToAssembly);
    assert_eq!(close_build_proofs(false, false, false, false), BuildProofs::Required);
    // cas-74cb: an epic with an assembly basis defers to its assembly.
    assert_eq!(close_build_proofs(false, false, false, true), BuildProofs::DeferredToAssembly);

    let task = Task {
        id: "cas-2664".into(),
        risk: vec![TaskRisk::Concurrency],
        ..Default::default()
    };
    let repo = tempfile::tempdir().unwrap();
    let mut cache = ScopedProofTargetCache::default();
    assert!(validate_risk_close_proofs_with_base_and_target_and_cache(
        &task,
        &["cas-cli/src/lib.rs".into()],
        repo.path(),
        repo.path(),
        None,
        None,
        BuildProofs::DeferredToAssembly,
        "macOS",
        &mut cache,
    )
    .is_ok());

}

/// cas-2664: the runner's `command=… result=PASS base=… head=…` line is a
/// receipt too; it used to be ignored, reading as "base None".
#[test]
fn scoped_proof_command_line_is_a_receipt_cas_2664() {
    let notes = "[2026-10-01 18:00] SCOPED_PROOF: command=scripts/run-scoped-tests.sh --proof -p cas --lib --test close_ops --test epic_verdict_cache result=PASS base=aaaa1111 head=bbbb2222";
    let receipt = scoped_proof_note_receipt(notes).expect("command line receipt");
    assert_eq!(receipt.base.as_deref(), Some("aaaa1111"));
    assert_eq!(receipt.head.as_deref(), Some("bbbb2222"));
    assert!(scoped_proof_note_covers(notes, &["close_ops".into(), "epic_verdict_cache".into()]).is_empty());
    assert_eq!(scoped_proof_note_covers(notes, &["other_module".into()]), vec!["other_module".to_string()]);
}

/// cas-2664: a long receipt is cited by its short file line; the file is
/// accepted only when its digest matches the cited id.
#[test]
fn scoped_proof_receipt_file_is_read_and_verified_cas_2664() {
    use sha2::Digest;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proof.receipt");
    let targets = (0..40).map(|i| format!("lib:module_{i}")).collect::<Vec<_>>().join(",");
    let payload = format!(
        "version=1\nresult=PASS\nhead_sha=bbbb2222\nbase_sha=aaaa1111\nchanged_files=3\ntargets={targets}\nworktree=/w\n"
    );
    let id = format!(
        "sp-{}",
        sha2::Sha256::digest(payload.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    std::fs::write(&path, format!("{payload}receipt_id={id}\n")).unwrap();
    let note = format!("[2026-10-01 18:00] SCOPED_PROOF_RECEIPT: id={id} path={}", path.display());
    assert!(note.len() < 1500 && targets.len() > 500);
    let receipt = scoped_proof_note_receipt(&note).expect("receipt file");
    assert_eq!(receipt.base.as_deref(), Some("aaaa1111"));
    assert_eq!(receipt.head.as_deref(), Some("bbbb2222"));
    assert!(scoped_proof_note_covers(&note, &["module_7".into(), "module_39".into()]).is_empty());

    // An edited file no longer matches its digest.
    std::fs::write(
        &path,
        format!("{}receipt_id={id}\n", payload.replace("result=PASS", "result=PASS\nextra=1")),
    )
    .unwrap();
    assert_eq!(scoped_proof_note_receipt(&note), None);
    // A citation naming a different id proves nothing.
    std::fs::write(&path, format!("{payload}receipt_id={id}\n")).unwrap();
    let wrong = note.replace(&id, &format!("sp-{}", "0".repeat(64)));
    assert_eq!(scoped_proof_note_receipt(&wrong), None);
}

#[test]
fn legacy_fragmented_proof_targets_cover_only_declared_modules() {
    let changed = vec![
        "cas-cli/src/rules.rs".into(),
        "cas-cli/src/core.rs".into(),
        "cas-cli/src/updates.rs".into(),
    ];
    let targets = vec![
        r#"["cas --lib rules""#.into(),
        r#""cas --lib core"]"#.into(),
    ];
    assert_eq!(
        uncovered_blast_radius_modules(std::path::Path::new("."), &changed, &targets),
        ["updates"]
    );
}

#[test]
fn supervisor_override_measurement_names_every_declared_risk_gap() {
    let mut task = Task::new("cas-8d38-risk".into(), "risk measurement".into());
    task.risk = vec![TaskRisk::Platform, TaskRisk::BlastRadius];
    task.proof_targets = vec!["lifecycle".into()];
    let gaps = declared_risk_close_gaps(
        &task,
        &["cas-cli/src/mcp/tools/service/core.rs".into()],
        std::path::Path::new("."),
        "macOS",
    );
    assert_eq!(gaps.len(), 2);
    assert!(gaps[0].contains("platform_proof missing evidence"));
    assert!(gaps[1].contains("uncovered source modules: mcp::tools::service::core"));
}

#[test]
fn blast_radius_names_modules_missing_from_proof_scope() {
    let changed = vec![
        "cas-cli/src/mcp/tools/core/task/lifecycle.rs".to_string(),
        "cas-cli/src/mcp/tools/service/core.rs".to_string(),
        "README.md".to_string(),
    ];
    assert_eq!(
        uncovered_blast_radius_modules(
            std::path::Path::new("."),
            &changed,
            &["lifecycle".to_string()]
        ),
        ["mcp::tools::service::core"]
    );
}

#[test]
fn blast_radius_ancestor_target_covers_descendant_modules() {
    let changed = paths(&[
        "cas-cli/src/cli/integrate/fs.rs",
        "cas-cli/src/cli/integrate/violet_retirement.rs",
        "cas-cli/src/cli/integrate/mod.rs",
        "cas-cli/src/cli/integrate/nested/deep.rs",
    ]);
    let module = "cli::integrate";
    let crate_qualified = format!("crate::{module}");
    for target in [
        module,
        "cli/integrate",
        "cas::cli::integrate",
        "cas_cli::cli::integrate",
        &crate_qualified,
        "cas-cli/src/cli/integrate",
        "cas -p cas --lib cli::integrate",
        "test(=cli::integrate)",
    ] {
        assert!(
            uncovered_blast_radius_modules(
                std::path::Path::new("."),
                &changed,
                &[target.to_string()]
            )
            .is_empty(),
            "{target} must cover cli::integrate::**"
        );
    }
    // The exact cas-48a6 rejection: proof_targets cli::integrate,cli::update,builtins.
    assert!(
        uncovered_blast_radius_modules(
            std::path::Path::new("."),
            &changed,
            &paths(&["cli::integrate", "cli::update", "builtins"]),
        )
        .is_empty()
    );
    // A sibling or a descendant target is not an ancestor.
    assert_eq!(
        uncovered_blast_radius_modules(
            std::path::Path::new("."),
            &paths(&["cas-cli/src/cli/integrate/fs.rs"]),
            &paths(&[
                "cli::update",
                "cli::integrate::vercel",
                "integrate::fs::extra"
            ]),
        ),
        ["cli::integrate::fs"]
    );
}

#[test]
fn blast_radius_leaf_and_full_path_targets_still_cover_their_module() {
    let changed = paths(&["cas-cli/src/cli/integrate/violet_retirement.rs"]);
    for target in [
        "violet_retirement",
        "integrate::violet_retirement",
        "cli::integrate::violet_retirement",
        "cli::integrate::violet_retirement::tests",
        "cas-cli/src/cli/integrate/violet_retirement.rs",
        "cas --lib violet_retirement",
    ] {
        assert!(
            uncovered_blast_radius_modules(
                std::path::Path::new("."),
                &changed,
                &[target.to_string()]
            )
            .is_empty(),
            "{target} must cover cli::integrate::violet_retirement"
        );
    }
}

#[test]
fn blast_radius_targets_no_longer_cover_modules_by_substring() {
    let changed = paths(&[
        "cas-cli/src/cli/integrate/violet.rs",
        "cas-cli/src/cli/update.rs",
        "cas-cli/src/builtins/ins.rs",
    ]);
    // Each target's normalized text contains a changed module name, which
    // the removed substring arm counted as coverage.
    assert_eq!(
        uncovered_blast_radius_modules(
            std::path::Path::new("."),
            &changed,
            &paths(&["violet_retirement", "updates", "skills::builtins_tests"]),
        ),
        ["builtins::ins", "cli::integrate::violet", "cli::update"]
    );
    // A crate alias only strips a prefix; it never covers by itself.
    assert_eq!(
        uncovered_blast_radius_modules(
            std::path::Path::new("."),
            &paths(&["cas-cli/src/update.rs"]),
            &paths(&["cas"])
        ),
        ["update"]
    );
}

#[test]
fn platform_and_loaded_notes_require_complete_receipts() {
    let mut task = Task::new("cas-risk-proof".into(), "risk proof".into());
    task.risk = vec![TaskRisk::Platform, TaskRisk::Concurrency];
    assert!(validate_risk_close_proofs(&task, &[], std::path::Path::new(".")).is_err());

    task.deliverables.platform_proofs = vec!["macOS command: cargo test -p cas --lib; result: PASS".into()];
    task.notes = "[2026-09-10] 🧪 LOADED_PROOF whole target under -j16, 3 loops; result: PASS".into();
    validate_risk_close_proofs(&task, &[], std::path::Path::new("."))
        .expect("complete proof notes should pass");
}

fn paths(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

/// cas-b4cc (GH #1023 finding 5): cas-7d62, a web CSS test declared
/// risk=platform, is told the risk looks wrong and how a supervisor
/// corrects it. The risk itself is not downgraded, and the platform proof
/// is still owed until that correction.
#[test]
fn web_only_platform_risk_warns_and_names_the_supervisor_correction_cas_b4cc() {
    let mut task = Task::new("cas-7d62".into(), "composer spacing test".into());
    task.risk = vec![TaskRisk::Platform];
    let web = paths(&[
        "web/src/composer.css",
        "web/e2e/composer.spec.ts",
        "docs/qa/notes.md",
    ]);

    let error = validate_risk_close_proofs(&task, &web, std::path::Path::new("."))
        .expect_err("platform proof is still owed until a supervisor corrects the risk");

    assert!(error.contains("web/src/composer.css"), "{error}");

    assert_eq!(task.risk, vec![TaskRisk::Platform], "the declared risk is never downgraded");

    // A satisfied platform proof still closes; the warning is advisory.
    task.deliverables.platform_proofs = vec!["macOS command: cargo test -p cas --lib; result: PASS".into()];
    validate_risk_close_proofs(&task, &web, std::path::Path::new("."))
        .expect("a complete receipt still satisfies the declared risk");
}

#[test]
fn native_platform_risk_keeps_its_proof_without_the_warning_cas_b4cc() {
    let mut task = Task::new("cas-native".into(), "macOS keychain".into());
    task.risk = vec![TaskRisk::Platform];
    for native in [
        paths(&["crates/cas-mux/src/pty.rs", "web/src/a.css"]),
        paths(&["macos/App/KeychainStore.swift"]),
        paths(&["macos/App/Info.plist"]),
    ] {
        assert_eq!(
            platform_risk_implausibility(&task, &native),
            None,
            "{native:?}"
        );
        let error = validate_risk_close_proofs(&task, &native, std::path::Path::new("."))
            .expect_err("native work keeps its platform proof");

        assert!(!error.contains("IMPLAUSIBLE"), "{error}");
    }
    // Unknown diff, or no platform risk: nothing to say.
    assert_eq!(platform_risk_implausibility(&task, &[]), None);
    task.risk = vec![TaskRisk::None];
    assert_eq!(
        platform_risk_implausibility(&task, &paths(&["web/src/a.css"])),
        None
    );
}

#[test]
fn platform_proof_accepts_typed_xcodebuild_pass_receipt() {
    let mut task = Task::new("cas-xcodebuild-proof".into(), "xcodebuild proof".into());
    task.risk = vec![TaskRisk::Platform];
    task.deliverables.platform_proofs = vec!["macOS xcodebuild -scheme App test; PASS".into()];

    validate_risk_close_proofs(&task, &[], std::path::Path::new("."))
        .expect("a typed xcodebuild PASS receipt should satisfy platform risk");
}

#[test]
fn platform_proof_result_ignores_failure_words_in_test_names() {
    let mut task = Task::new("cas-platform-test-name".into(), "platform proof".into());
    task.risk = vec![TaskRisk::Platform];
    for test in [
        "running_hub_without_public_origin_preserves_transport_failure_cause",
        "running_hub_fail_branch",
    ] {
        task.deliverables.platform_proofs =
            vec![format!("macOS command: cargo test {test}; result: PASS; exit 0")];
        validate_risk_close_proofs(&task, &[], std::path::Path::new("."))
            .expect("failure words in test names must not veto a passing result");
    }

    for result in ["result: FAIL; exit 0", "result: PASS; exit 1"] {
        task.deliverables.platform_proofs = vec![format!(
            "macOS command: cargo test running_hub_without_public_origin_preserves_transport_failure_cause; {result}"
        )];
        assert!(
            validate_risk_close_proofs(&task, &[], std::path::Path::new(".")).is_err(),
            "a failed result must still be rejected: {result}"
        );
    }
}

#[test]
fn loaded_proof_accepts_typed_non_rust_target_receipt() {
    let mut task = Task::new("cas-non-rust-proof".into(), "non-Rust proof".into());
    task.risk = vec![TaskRisk::Concurrency];
    task.notes =
        "[2026-09-14] 🧪 LOADED_PROOF non-Rust target: pnpm test -j16; 3 runs; PASS".into();

    validate_loaded_proof(&task)
        .expect("a typed non-Rust -j16 receipt should satisfy concurrency risk");
}

#[test]
fn incomplete_typed_receipts_name_the_missing_evidence() {
    let mut task = Task::new("cas-incomplete-platform-proof".into(), "proof diagnostics".into());
    task.risk = vec![TaskRisk::Platform];
    task.deliverables.platform_proofs = vec!["macOS result: PASS".into()];
    let error = validate_risk_close_proofs(&task, &[], std::path::Path::new("."))
        .expect_err("a platform receipt without a command must remain rejected");

    task.id = "cas-incomplete-loaded-proof".into();
    task.risk = vec![TaskRisk::Concurrency];
    task.notes = "[2026-09-14] 🧪 LOADED_PROOF non-Rust target: pnpm test -j16; 2 runs; PASS".into();
    let error = validate_loaded_proof(&task)
        .expect_err("a loaded receipt with fewer than three runs must remain rejected");
}

#[test]
fn proof_receipts_bound_numeric_fields_and_reject_contradictions() {
    let loaded_negatives = [
        "whole target; -j16; 2 runs; receipt=1234; PASS",
        "whole target; -j16; runs; receipt=1234; PASS",
        "whole target; -j160; 3 runs; PASS",
        "whole target; -j16; 3 runs; PASS; exit 2",
        "whole target; -j16; 3 runs; PASS; status=2",
        "whole target; -j16; 3 runs; PASS; exit code 2",
    ];
    for receipt in loaded_negatives {
        let mut task = Task::new("cas-loaded-negative".into(), "loaded proof".into());
        task.risk = vec![TaskRisk::Concurrency];
        task.notes = format!("[2026-09-14] 🧪 LOADED_PROOF {receipt}");
        assert!(
            validate_loaded_proof(&task).is_err(),
            "ambiguous or contradictory loaded receipt must be rejected: {receipt}"
        );
    }

    let platform_negatives = [
        "macOS xcodebuild; PASS; exit 2",
        "macOS npm test; PASS; status=3",
        "macOS xcodebuild; PASS; exit code 2",
        "macOS xcodebuild; not pass; result=PASS",
        "macOS xcodebuild; not passed",
        "macOS xcodebuild; not successful",
        "macOS xcodebuild; not green",
    ];
    for receipt in platform_negatives {
        let mut task = Task::new("cas-platform-negative".into(), "platform proof".into());
        task.risk = vec![TaskRisk::Platform];
        task.deliverables.platform_proofs = vec![receipt.to_string()];
        assert!(
            validate_risk_close_proofs(&task, &[], std::path::Path::new(".")).is_err(),
            "contradictory platform receipt must be rejected: {receipt}"
        );
    }

    let positive_receipts = [
        "whole target; cargo test -j16; loops: 4; result=SUCCESS",
        "non-Rust target: pnpm test --jobs=16; three runs; status 0",
    ];
    for receipt in positive_receipts {
        let mut task = Task::new("cas-loaded-positive".into(), "loaded proof".into());
        task.risk = vec![TaskRisk::Concurrency];
        task.notes = format!("[2026-09-14] 🧪 LOADED_PROOF {receipt}");
        validate_loaded_proof(&task)
            .expect("valid cross-ecosystem loaded receipt should pass");
    }

    let platform_positives = [
        "macOS xcodebuild; PASS; exit code 0",
        "macOS npm test; status code 0",
    ];
    for receipt in platform_positives {
        let mut task = Task::new("cas-platform-positive".into(), "platform proof".into());
        task.risk = vec![TaskRisk::Platform];
        task.deliverables.platform_proofs = vec![receipt.to_string()];
        validate_risk_close_proofs(&task, &[], std::path::Path::new("."))
            .expect("valid coded-zero platform receipt should pass");
    }
}

fn scoped_proof_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let source = dir
        .path()
        .join("cas-cli/src/mcp/tools/service/factory_ops.rs");
    let test = dir.path().join("cas-cli/tests/factory_mcp_ops_test.rs");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::create_dir_all(test.parent().unwrap()).unwrap();
    std::fs::write(
        source,
        "pub(super) async fn factory_worker_status() {}\n",
    )
    .unwrap();
    std::fs::write(
        test,
        "async fn test_worker_status() { mcp::tools::service::factory_ops::worker_status(); }\n",
    )
    .unwrap();
    dir
}

fn install_scoped_proof_checker(dir: &std::path::Path) -> bool {
    let checker = crate::test_paths::workspace_root()
        .join("scripts/check-scoped-test-surface.sh");
    if !checker.is_file() {
        eprintln!(
            "SKIP: scoped proof gate regression needs checker at {}",
            checker.display()
        );
        return false;
    }
    let destination = dir.join("scripts/check-scoped-test-surface.sh");
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    std::fs::copy(checker, destination).unwrap();
    true
}

fn initialize_scoped_proof_git_fixture(dir: &std::path::Path) {
    let status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success());
    let status = crate::bounded_process::Command::new("git")
        .args(["add", "."])
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success());
    let status = crate::bounded_process::Command::new("git")
        .args([
            "-c",
            "user.name=scoped-proof-test",
            "-c",
            "user.email=scoped-proof-test@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ])
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn scoped_proof_gate_and_surface_checker_agree_on_multi_area_diff() {
    let dir = tempfile::tempdir().unwrap();
    if !install_scoped_proof_checker(dir.path()) {
        return;
    }
    let target_repo = tempfile::tempdir().unwrap();
    let target_checker = target_repo
        .path()
        .join("scripts/check-scoped-test-surface.sh");
    std::fs::create_dir_all(target_checker.parent().unwrap()).unwrap();
    std::fs::copy(
        dir.path().join("scripts/check-scoped-test-surface.sh"),
        &target_checker,
    )
    .unwrap();

    let files = [
        "cas-cli/src/builtins/skills/demo/SKILL.md",
        "cas-cli/src/hub.rs",
        "cas-cli/tests/builtin_archive_portability_test.rs",
        "cas-cli/tests/builtin_demo_test.rs",
        "cas-cli/tests/builtin_flavor_drift_test.rs",
        "cas-cli/tests/agent_definition_contract_test.rs",
        "cas-cli/tests/factory_codex_skill_guardrails.rs",
        "cas-cli/tests/hub_contract_test.rs",
        "cas-cli/tests/mcp_tools_test.rs",
        "cas-cli/tests/mcp_tools_test/task_tools/operations.rs",
    ];
    for file in files {
        let path = dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body = if file.ends_with("hub.rs") {
            "pub fn supervisor_sessions() {}\n"
        } else if file.ends_with("hub_contract_test.rs") {
            "fn covers_hub() { cas::hub::supervisor_sessions(); }\n"
        } else if file.ends_with("builtin_demo_test.rs") {
            "const SOURCE: &str = \"cas-cli/src/builtins/skills/demo/SKILL.md\";\nconst CATALOG: &str = \"skills/demo/SKILL.md\";\n"
        } else {
            "fn fixture() {}\n"
        };
        std::fs::write(path, body).unwrap();
    }
    initialize_scoped_proof_git_fixture(dir.path());
    let status = crate::bounded_process::Command::new("git")
        .args(["checkout", "-qb", "changed"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let changed = [
        "cas-cli/src/builtins/skills/demo/SKILL.md",
        "cas-cli/src/hub.rs",
        "cas-cli/tests/mcp_tools_test/task_tools/operations.rs",
    ];
    for file in changed {
        use std::io::Write;
        let path = dir.path().join(file);
        let mut handle = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap();
        writeln!(handle, "// multi-area diff").unwrap();
    }
    let status = crate::bounded_process::Command::new("git")
        .args(["add", "."])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let status = crate::bounded_process::Command::new("git")
        .args([
            "-c",
            "user.name=scoped-proof-test",
            "-c",
            "user.email=scoped-proof-test@example.invalid",
            "commit",
            "-qm",
            "multi-area change",
        ])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let changed = changed
        .iter()
        .map(|file| (*file).to_string())
        .collect::<Vec<_>>();
    let mut cache = ScopedProofTargetCache::default();
    let targets = required_scoped_proof_targets(
        dir.path(),
        target_repo.path(),
        &changed,
        &mut cache,
    )
    .unwrap();
    let reordered = changed.iter().rev().cloned().collect::<Vec<_>>();
    assert_eq!(
        required_scoped_proof_targets(
            dir.path(),
            target_repo.path(),
            &reordered,
            &mut cache,
        )
        .unwrap(),
        targets,
        "the same changed-path set must reuse the close-local cache"
    );
    assert_eq!(cache.entries.len(), 1);
    // Canonicalization sorts/deduplicates the checker targets; coverage
    // agrees by set, independently of the checker's traversal order.
    let expected = [
        "hub_contract_test".to_string(),
        "mcp_tools_test".to_string(),
        "builtin_archive_portability_test".to_string(),
        "builtin_flavor_drift_test".to_string(),
        "agent_definition_contract_test".to_string(),
        "factory_codex_skill_guardrails".to_string(),
        "builtin_demo_test".to_string(),
    ]
    .into_iter()
    .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        targets.iter().cloned().collect::<std::collections::BTreeSet<_>>(),
        expected
    );
    assert_eq!(targets.len(), expected.len(), "canonical targets must be unique");

    let checker = dir.path().join("scripts/check-scoped-test-surface.sh");
    let actual_diff = crate::bounded_process::Command::new("bash")
        .arg(&checker)
        .args(["--resolve-targets", "--base", "main", "--"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        actual_diff.status.success(),
        "surface checker could not resolve the committed multi-area diff: {}",
        String::from_utf8_lossy(&actual_diff.stderr)
    );
    let actual_diff_args = String::from_utf8_lossy(&actual_diff.stdout);
    for target in &targets {
        assert!(
            actual_diff_args.contains(&format!("--test {target}")),
            "committed diff omitted gate target {target}: {actual_diff_args}"
        );
    }
    let status = crate::bounded_process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        status.status.success() && status.stdout.is_empty(),
        "surface checker must not write inside the inspected repo: {}",
        String::from_utf8_lossy(&status.stdout)
    );

    let mut command = crate::bounded_process::Command::new("bash");
    command
        .arg(checker)
        .args(["--base", "HEAD", "--paths-from-stdin", "--", "-p", "cas", "--lib"]);
    for target in &targets {
        command.args(["--test", target]);
    }
    command
        .current_dir(dir.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().unwrap();
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "{}", changed.join("\n")).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "surface checker rejected the gate command: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// cas-0db7: the gate resolves the task's attributed paths, but `--proof`
/// validates the whole `merge-base(base)..HEAD` diff. With a neighbour's
/// skill edit inside that range, the refusal's suggested command must name
/// every target `--proof` will require, so running it exactly as printed
/// passes the checker's validation. The gate-only command is what failed.
#[test]
fn scoped_proof_refusal_suggests_every_target_proof_validation_requires_cas_0db7() {
    let dir = tempfile::tempdir().unwrap();
    if !install_scoped_proof_checker(dir.path()) {
        return;
    }
    let p = dir.path();
    let write = |relative: &str, body: &str| {
        let path = p.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    let commit = |message: &str| {
        let status = crate::bounded_process::Command::new("git")
            .args([
                "-c",
                "user.name=scoped-proof-test",
                "-c",
                "user.email=scoped-proof-test@example.invalid",
                "commit",
                "-qam",
                message,
            ])
            .current_dir(p)
            .status()
            .unwrap();
        assert!(status.success());
    };
    for target in [
        "mcp_tools_test",
        "builtin_archive_portability_test",
        "builtin_flavor_drift_test",
        "agent_definition_contract_test",
        "factory_codex_skill_guardrails",
        "builtin_doc_hygiene_test",
    ] {
        write(
            &format!("cas-cli/tests/{target}.rs"),
            &format!("// {target}\n"),
        );
    }
    write("cas-cli/Cargo.toml", "[package]\nname = \"cas\"\n");
    write("cas-cli/src/builtins/skills/demo/SKILL.md", "# demo\n");
    initialize_scoped_proof_git_fixture(p);
    let base = resolve_branch_sha(p, "HEAD").unwrap();
    // A neighbour's skill edit lands in the range before the delivery.
    write("cas-cli/src/builtins/skills/demo/SKILL.md", "# demo v2\n");
    commit("neighbour skill edit");
    // The delivery itself touches one integration test.
    write("cas-cli/tests/mcp_tools_test.rs", "// mcp_tools_test v2\n");
    commit("delivery");

    let attributed = vec!["cas-cli/tests/mcp_tools_test.rs".to_string()];
    let mut cache = ScopedProofTargetCache::default();
    let gate_targets = required_scoped_proof_targets(p, p, &attributed, &mut cache).unwrap();
    assert!(
        gate_targets.contains(&"mcp_tools_test".to_string()),
        "{gate_targets:?}"
    );
    let proof_targets =
        proof_validation_targets(p, p, Some(&base)).expect("the checker resolves the range");
    assert!(
        proof_targets.contains(&"builtin_doc_hygiene_test".to_string()),
        "{proof_targets:?}"
    );
    assert!(
        !gate_targets.contains(&"builtin_doc_hygiene_test".to_string()),
        "precondition: the gate's own list is narrower than --proof's: {gate_targets:?}"
    );

    let checker = p.join("scripts/check-scoped-test-surface.sh");
    let validate = |command: &str| {
        let args: Vec<&str> = command
            .split_once("run-scoped-tests.sh --proof ")
            .unwrap()
            .1
            .split_whitespace()
            .collect();
        crate::bounded_process::Command::new("bash")
            .arg(&checker)
            .args(["--base", base.as_str(), "--"])
            .args(&args)
            .current_dir(p)
            .output()
            .unwrap()
    };

    let suggested = suggested_scoped_proof_command(&gate_targets, p, p, Some(&base));
    for target in gate_targets.iter().chain(proof_targets.iter()) {
        assert!(
            suggested.contains(&format!("--test {target}")),
            "{target} missing from {suggested}"
        );
    }
    let passed = validate(&suggested);
    assert!(
        passed.status.success(),
        "the suggested command must pass --proof validation: {}",
        String::from_utf8_lossy(&passed.stderr)
    );

    let gate_only = validate(&scoped_proof_command(&gate_targets, Some(&base)));
    assert!(
        !gate_only.status.success(),
        "the gate-only command was the defect"
    );
}

#[test]
fn scoped_proof_drops_nested_module_without_cargo_target() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("cas-cli/tests/hooks_test/mod.rs");
    std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
    std::fs::write(nested, "mod helper {}\n").unwrap();

    assert_eq!(
        scoped_proof_test_target(dir.path(), "cas-cli/tests/hooks_test/mod.rs"),
        None,
        "a module file without tests/<name>.rs, tests/<name>/main.rs, or [[test]] is not a Cargo target"
    );
}

#[test]
fn scoped_proof_accepts_directory_main_target() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("cas-cli/tests/hooks_test/main.rs");
    std::fs::create_dir_all(main.parent().unwrap()).unwrap();
    std::fs::write(main, "fn main() {}\n").unwrap();

    assert_eq!(
        scoped_proof_test_target(dir.path(), "cas-cli/tests/hooks_test/mod.rs"),
        Some("hooks_test".to_string())
    );
}

#[test]
fn scoped_proof_accepts_manifest_test_target() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("cas-cli/Cargo.toml");
    let entry = dir.path().join("cas-cli/tests/hooks_test/entry.rs");
    std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
    std::fs::write(
        manifest,
        "[[test]]\nname = \"custom_hooks\"\npath = \"tests/hooks_test/entry.rs\"\n",
    )
    .unwrap();
    std::fs::write(entry, "#[test] fn hook_contract() {}\n").unwrap();

    assert_eq!(
        scoped_proof_test_target(dir.path(), "cas-cli/tests/hooks_test/entry.rs"),
        Some("custom_hooks".to_string())
    );
}

#[test]
fn scoped_proof_ignores_bare_identifier_collisions() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("cas-cli/src/hub.rs");
    let test = dir.path().join("cas-cli/tests/hub_contract_test.rs");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::create_dir_all(test.parent().unwrap()).unwrap();
    std::fs::write(source, "pub(super) fn supervisor_sessions() {}\n").unwrap();
    std::fs::write(test, "#[test] fn test_supervisor_sessions() {}\n").unwrap();

    let mut cache = ScopedProofTargetCache::default();
    assert!(required_scoped_proof_targets(
        dir.path(),
        dir.path(),
        &["cas-cli/src/hub.rs".to_string()],
        &mut cache,
    )
    .unwrap()
    .is_empty());
}

#[test]
fn scoped_proof_accepts_qualified_symbol_reference() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("cas-cli/src/hub.rs");
    let test = dir.path().join("cas-cli/tests/hub_contract_test.rs");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::create_dir_all(test.parent().unwrap()).unwrap();
    std::fs::write(source, "pub(super) fn supervisor_sessions() {}\n").unwrap();
    std::fs::write(
        test,
        "#[test] fn test_sessions() { cas::hub::supervisor_sessions(); }\n",
    )
    .unwrap();

    let mut cache = ScopedProofTargetCache::default();
    assert_eq!(
        required_scoped_proof_targets(
            dir.path(),
            dir.path(),
            &["cas-cli/src/hub.rs".to_string()],
            &mut cache,
        )
        .unwrap(),
        ["hub_contract_test".to_string()]
    );
}

#[test]
fn scoped_proof_accepts_supervisor_full_run_receipt() {
    let dir = scoped_proof_fixture();
    let mut task = Task::new("cas-full-run-proof".into(), "full run proof".into());
    let changed = vec!["cas-cli/src/mcp/tools/service/factory_ops.rs".to_string()];
    task.notes = "[2026-09-11] 📝 PROGRESS SCOPED_PROOF: command=cargo nextest run -p cas --all-targets log=/home/pippenz/.cas/artifacts/cas-full-run-proof/full-run.log targets=lib:factory_ops,test:factory_mcp_ops_test result=PASS".into();

    validate_risk_close_proofs(&task, &changed, dir.path())
        .expect("a registered supervisor's equivalent full-run receipt should cover targets");
}

#[test]
fn scoped_proof_close_names_unrun_integration_target_and_command() {
    let dir = scoped_proof_fixture();
    let mut task = Task::new("cas-scoped-proof".into(), "scoped proof".into());
    let changed = vec!["cas-cli/src/mcp/tools/service/factory_ops.rs".to_string()];
    let error = validate_risk_close_proofs(&task, &changed, dir.path())
        .expect_err("missing integration proof must refuse close");
    assert!(error.contains("factory_mcp_ops_test"), "{error}");

    task.notes = "[2026-09-10] 📝 PROGRESS SCOPED_PROOF: targets=lib:factory_ops,test:factory_mcp_ops_test result=PASS"
        .into();
    validate_risk_close_proofs(&task, &changed, dir.path())
        .expect("the recorded integration target should satisfy close");
}

#[test]
fn scoped_proof_uses_latest_receipt_when_an_earlier_one_is_partial() {
    let dir = scoped_proof_fixture();
    let mut task = Task::new("cas-latest-proof".into(), "latest proof".into());
    let changed = vec!["cas-cli/src/mcp/tools/service/factory_ops.rs".to_string()];
    task.notes = concat!(
        "[2026-09-11] 📝 PROGRESS SCOPED_PROOF: ",
        "targets=lib:factory_ops result=PASS\n",
        "[2026-09-11] 📝 PROGRESS SCOPED_PROOF: ",
        "targets=lib:factory_ops,test:factory_mcp_ops_test result=PASS",
    )
    .into();

    validate_risk_close_proofs(&task, &changed, dir.path())
        .expect("a later complete receipt should supersede an earlier partial receipt");
}

#[test]
fn scoped_proof_work_target_receipt_requires_matching_base() {
    let expected_base = "a".repeat(40);
    let dir = scoped_proof_fixture();
    assert_eq!(
        scoped_proof_command(
            &[
                "factory_ops".to_string(),
                "factory_mcp_ops_test".to_string(),
            ],
            Some(&expected_base),
        ),
        format!(
            "SCOPED_PROOF_BASE={expected_base} scripts/run-scoped-tests.sh --proof -p cas --lib --test factory_ops --test factory_mcp_ops_test"
        )
    );
    let mut task = Task::new("cas-work-target-proof".into(), "work target proof".into());
    task.notes = format!(
        "[2026-09-11] 📝 PROGRESS SCOPED_PROOF: SCOPED_PROOF_BASE={expected_base} targets=lib:factory_ops,test:factory_mcp_ops_test result=PASS"
    );
    let changed = vec!["cas-cli/src/mcp/tools/service/factory_ops.rs".to_string()];

    validate_risk_close_proofs_with_base(&task, &changed, dir.path(), Some(&expected_base))
        .expect("a scoped receipt with the WorkTarget merge base should pass");

    task.notes = task.notes.replace(&expected_base, &"b".repeat(40));
    let error =
        validate_risk_close_proofs_with_base(&task, &changed, dir.path(), Some(&expected_base))
            .expect_err(
                "a scoped receipt from origin/main must not satisfy a WorkTarget close",
            );
    assert!(error.contains("SCOPED_PROOF_BASE"), "{error}");
    assert!(error.contains(&expected_base), "{error}");
}

#[test]
fn scoped_proof_accepts_unambiguous_abbreviated_base() {
    let dir = scoped_proof_fixture();
    initialize_scoped_proof_git_fixture(dir.path());
    let output = crate::bounded_process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success());
    let expected_base = String::from_utf8(output.stdout).unwrap().trim().to_string();
    let abbreviated = &expected_base[..10];
    let mut task = Task::new("cas-short-base".into(), "scoped proof".into());
    task.notes = format!(
        "[2026-09-23] 📝 PROGRESS SCOPED_PROOF: base={abbreviated} targets=lib:factory_ops,test:factory_mcp_ops_test result=PASS"
    );
    let changed = vec!["cas-cli/src/mcp/tools/service/factory_ops.rs".to_string()];
    validate_risk_close_proofs_with_base(&task, &changed, dir.path(), Some(&expected_base))
        .expect("git must resolve an unambiguous abbreviated base");

    task.notes = task.notes.replace(abbreviated, "deadbeef00");
    assert!(
        validate_risk_close_proofs_with_base(&task, &changed, dir.path(), Some(&expected_base))
            .is_err(),
        "an abbreviation that does not resolve to the base must be rejected"
    );
}

#[test]
fn scoped_proof_rejection_explains_which_base_the_delivery_must_use() {
    // cas-9c1e: a worker hitting this used to be told only *what* base to
    // use, while the command it was told to run produced a receipt the very
    // next check rejected. The message must say what the base is.
    let dir = scoped_proof_fixture();
    let expected_base = "c".repeat(40);
    let mut task = Task::new("cas-base-guidance".into(), "base guidance".into());
    task.notes = format!(
        "[2026-09-18] 📝 PROGRESS SCOPED_PROOF: targets=lib:factory_ops,test:factory_mcp_ops_test result=PASS base={}",
        "d".repeat(40)
    );
    let changed = vec!["cas-cli/src/mcp/tools/service/factory_ops.rs".to_string()];

    let error =
        validate_risk_close_proofs_with_base(&task, &changed, dir.path(), Some(&expected_base))
            .expect_err("a receipt from another base must not satisfy this delivery");
    assert!(error.contains(&expected_base), "{error}");

    task.notes = format!(
        "[2026-09-18] 📝 PROGRESS SCOPED_PROOF: targets=lib:factory_ops,test:factory_mcp_ops_test result=PASS base={expected_base}"
    );
    validate_risk_close_proofs_with_base(&task, &changed, dir.path(), Some(&expected_base))
        .expect("a receipt on the delivery's own base closes");
}

fn consolidated_inventory_fixture(
    _env: &mut crate::test_env_guard::TestEnvGuard,
) -> (tempfile::TempDir, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let files = [
        (
            "cas-cli/Cargo.toml",
            "[package]\nname=\"cas\"\nversion=\"0.1.0\"\nautotests=false\n[[test]]\nname=\"integration_cloud\"\npath=\"tests/integration/cloud.rs\"\n[[test]]\nname=\"integration_factory\"\npath=\"tests/integration/factory.rs\"\n[[test]]\nname=\"builtin_archive_portability_test\"\npath=\"tests/builtin_archive_portability_test.rs\"\n",
        ),
        (
            "cas-cli/tests/integration/cloud.rs",
            "#[path = \"../retrieval_eval_test.rs\"] mod retrieval_eval_test;\n",
        ),
        (
            "cas-cli/tests/integration/factory.rs",
            "#[path = \"../distributed_factory_test.rs\"] mod distributed_factory_test;\n",
        ),
        (
            "cas-cli/tests/retrieval_eval_test.rs",
            "// unchanged original suite\n",
        ),
        (
            "cas-cli/tests/distributed_factory_test.rs",
            "// unchanged original suite\n",
        ),
        (
            "cas-cli/tests/builtin_archive_portability_test.rs",
            "// archive guard\n",
        ),
    ];
    for (path, body) in files {
        let path = repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    std::fs::create_dir_all(repo.join("scripts")).unwrap();
    std::fs::copy(
        crate::test_paths::workspace_root().join("scripts/cas-test-targets.py"),
        repo.join("scripts/cas-test-targets.py"),
    )
    .unwrap();
    initialize_scoped_proof_git_fixture(repo);
    let target = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(target.path().join("scripts")).unwrap();
    std::fs::write(
        target.path().join("scripts/check-scoped-test-surface.sh"),
        concat!(
            "#!/bin/bash\n",
            "printf '%s\\n' 'CHECKER_READY'\n",
            "while IFS= read -r path; do printf '%s\\n' \"$path\"; done > checker-paths.txt\n",
            "printf '%s\\n' 'SCOPED_PROOF_TARGET_ARGS: --test retrieval_eval_test --test distributed_factory_test'\n",
        ),
    )
    .unwrap();
    (dir, target)
}

/// cas-74cb: a surface checker that outlives its bound refuses the close
/// with a named reason instead of holding the MCP call past its deadline,
/// and the advisory suggestion run gives up on the same bound. Either way
/// the checker's process group is reaped, not left running.
#[cfg(unix)]
#[test]
fn scoped_surface_checker_is_bounded_and_fails_closed_cas_74cb() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    std::fs::create_dir_all(repo.join("scripts")).unwrap();
    std::fs::write(repo.join("seed.txt"), "seed\n").unwrap();
    initialize_scoped_proof_git_fixture(repo);
    std::fs::write(
        repo.join("scripts/check-scoped-test-surface.sh"),
        "#!/bin/bash\nsleep 30\nprintf '%s\\n' 'SCOPED_PROOF_TARGET_ARGS: --test late_target'\n",
    )
    .unwrap();
    let bound = std::time::Duration::from_millis(300);
    let changed = vec!["cas-cli/src/hub.rs".to_string()];

    let started = std::time::Instant::now();
    let unresolved = resolve_scoped_proof_targets_without_cache(repo, repo, &changed, bound)
        .expect_err("a checker past its bound must not resolve targets");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "the checker escaped its bound: {:?}",
        started.elapsed()
    );
    assert!(
        unresolved.contains("SCOPED PROOF SURFACE UNRESOLVED")
            && unresolved.contains("1 changed path(s)"),
        "{unresolved}"
    );

    let started = std::time::Instant::now();
    assert_eq!(proof_validation_targets_within(repo, repo, None, bound), None);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "the suggestion run escaped its bound: {:?}",
        started.elapsed()
    );
}

#[test]
fn consolidated_inventory_repairs_legacy_checker_and_fallback_targets_cas_d1ee() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (dir, target) = consolidated_inventory_fixture(&mut env);
    let repo = dir.path();
    let changed = vec![
        "cas-cli/tests/retrieval_eval_test.rs".into(),
        "cas-cli/tests/distributed_factory_test.rs".into(),
    ];
    let mut cache = ScopedProofTargetCache::default();
    let required =
        required_scoped_proof_targets(repo, target.path(), &changed, &mut cache).unwrap();
    assert_eq!(required, ["integration_cloud", "integration_factory"]);
    assert_eq!(
        std::fs::read_to_string(repo.join("checker-paths.txt")).unwrap(),
        "cas-cli/tests/distributed_factory_test.rs\ncas-cli/tests/retrieval_eval_test.rs\n",
        "checker must consume the complete path request before returning"
    );
    let fallback = legacy_required_scoped_proof_targets(repo, &changed);
    assert_eq!(
        fallback,
        [
            "builtin_archive_portability_test",
            "integration_cloud",
            "integration_factory"
        ]
    );
    let command = suggested_scoped_proof_command(&required, repo, target.path(), None);
    assert!(
        command.contains("--test integration_cloud")
            && command.contains("--test integration_factory"),
        "{command}"
    );
    assert!(
        !command.contains("--test retrieval_eval_test")
            && !command.contains("--test distributed_factory_test"),
        "{command}"
    );
    assert!(canonical_scoped_proof_targets(repo, vec!["missing_target".into()]).is_none());
    std::fs::write(
        repo.join("scripts/cas-test-targets.py"),
        "raise SystemExit(1)\n",
    )
    .unwrap();
    let mut widened = legacy_required_scoped_proof_targets(repo, &changed);
    widened.sort();
    assert_eq!(
        widened,
        [
            "builtin_archive_portability_test",
            "integration_cloud",
            "integration_factory"
        ]
    );
}

/// cas-728e: old suite names must never escape in the close suggestion.
/// Check the real checkout against Cargo's target inventory, rather than a
/// fixture whose default auto-discovery accidentally makes stale names valid.
#[test]
fn builtin_suggestion_uses_cargo_metadata_targets_cas_728e() {
    let repo = crate::test_paths::workspace_root();
    let target = tempfile::tempdir().unwrap();
    let aliases = [
        "agent_definition_contract_test",
        "builtin_doc_hygiene_test",
        "builtin_skill_description_test",
        "factory_codex_skill_guardrails",
    ]
    .map(str::to_string);
    let command = suggested_scoped_proof_command(&aliases, &repo, target.path(), None);
    let prescribed = parse_scoped_proof_target_args(&format!(
        "SCOPED_PROOF_TARGET_ARGS: {}",
        command.split_once("--lib ").unwrap().1,
    ))
    .unwrap();
    assert_eq!(prescribed, ["integration_contracts"], "{command}");

    let output = crate::bounded_process::Command::new("cargo")
        .args(["metadata", "--no-deps", "--offline", "--format-version", "1"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let package = metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|package| package["name"] == "cas")
        .unwrap();
    let cargo_targets: std::collections::BTreeSet<&str> = package["targets"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|target| target["kind"].as_array().unwrap().iter().any(|kind| kind == "test"))
        .map(|target| target["name"].as_str().unwrap())
        .collect();
    for name in &prescribed {
        assert!(cargo_targets.contains(name.as_str()), "nonexistent target in {command}");
    }
    let all_aliases = scoped_proof_test_inventory(&repo).into_keys().collect::<Vec<_>>();
    assert!(!all_aliases.is_empty());
    let all_command = suggested_scoped_proof_command(&all_aliases, &repo, target.path(), None);
    let all_prescribed = parse_scoped_proof_target_args(&format!(
        "SCOPED_PROOF_TARGET_ARGS: {}",
        all_command.split_once("--lib ").unwrap().1,
    ))
    .unwrap();
    assert_eq!(
        all_prescribed.iter().map(String::as_str).collect::<std::collections::BTreeSet<_>>(),
        cargo_targets,
        "every suite must prescribe its existing Cargo harness: {all_command}",
    );
    let required = canonical_scoped_proof_targets(&repo, aliases.to_vec()).unwrap();
    assert!(scoped_proof_note_covers(
        "SCOPED_PROOF: targets=lib,test:integration_contracts result=PASS",
        &required,
    ).is_empty());
    assert_eq!(scoped_proof_note_covers(
        "SCOPED_PROOF: targets=lib,test:agent_definition_contract_test result=PASS",
        &required,
    ), ["integration_contracts"]);
}

#[test]
fn unknown_suggestion_target_fails_closed_cas_728e() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (repo, target) = consolidated_inventory_fixture(&mut env);
    let command = suggested_scoped_proof_command(
        &["missing_suite".into()], repo.path(), target.path(), None,
    );
    assert!(command.starts_with("SCOPED PROOF SURFACE UNRESOLVED"), "{command}");
    assert!(!command.contains("--test"), "{command}");
}

#[test]
fn draining_checker_returns_consolidated_targets_after_the_child_is_ready() {
    use std::io::{BufRead, BufReader, Read, Write};

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (repo, target) = consolidated_inventory_fixture(&mut env);
    let mut child = crate::bounded_process::Command::new("bash")
        .arg(target.path().join("scripts/check-scoped-test-surface.sh"))
        .args([
            "--resolve-targets",
            "--base",
            "HEAD",
            "--paths-from-stdin",
            "--",
        ])
        .current_dir(repo.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    stdout.read_line(&mut ready).unwrap();
    assert_eq!(ready, "CHECKER_READY\n");
    // The handshake deliberately schedules the child first. It retains
    // its stdin reader until the parent supplies every path and EOF;
    // no sleep or race-dependent early-exit assumption is needed.
    let paths = "cas-cli/tests/distributed_factory_test.rs\ncas-cli/tests/retrieval_eval_test.rs\n";
    child
        .stdin
        .take()
        .unwrap()
        .write_all(paths.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let mut response = String::new();
    stdout.read_to_string(&mut response).unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.path().join("checker-paths.txt")).unwrap(),
        paths
    );
    let legacy_targets = parse_scoped_proof_target_args(&response).unwrap();
    assert_eq!(
        legacy_targets,
        ["retrieval_eval_test", "distributed_factory_test"]
    );
    assert_eq!(
        canonical_scoped_proof_targets(repo.path(), legacy_targets).unwrap(),
        ["integration_cloud", "integration_factory"]
    );
}

/// cas-4cbb: a factory worker's close carries no build proof. The same
/// diff and risk that refuse a supervisor close without a scoped receipt
/// or loaded proof pass when the proofs are deferred to epic assembly.
#[test]
fn worker_close_needs_no_scoped_or_loaded_proof_when_deferred_to_assembly() {
    let dir = scoped_proof_fixture();
    let mut task = Task::new("cas-4cbb-close".into(), "worker close".into());
    task.risk = vec![TaskRisk::Concurrency];
    let changed = vec!["cas-cli/src/mcp/tools/service/factory_ops.rs".to_string()];
    let expected_base = "a".repeat(40);
    let mut cache = ScopedProofTargetCache::default();

    let required = validate_risk_close_proofs_with_base_and_target_and_cache(
        &task,
        &changed,
        dir.path(),
        dir.path(),
        Some(&expected_base),
        None,
        BuildProofs::Required,
        "macOS",
        &mut cache,
    );
    assert!(
        required.is_err(),
        "a non-worker close still needs its proofs"
    );

    validate_risk_close_proofs_with_base_and_target_and_cache(
        &task,
        &changed,
        dir.path(),
        dir.path(),
        Some(&expected_base),
        None,
        BuildProofs::DeferredToAssembly,
        "macOS",
        &mut cache,
    )
    .expect("a worker close needs neither a scoped receipt nor a loaded proof");

    // cas-90e8 (L3 P2): a worker cannot run the macOS platform command,
    // so platform proof defers to assembly with the build proofs; a
    // non-worker close still owes the receipt.
    task.risk = vec![TaskRisk::Platform];
    validate_risk_close_proofs_with_base_and_target_and_cache(
        &task,
        &changed,
        dir.path(),
        dir.path(),
        Some(&expected_base),
        None,
        BuildProofs::DeferredToAssembly,
        "macOS",
        &mut cache,
    )
    .expect("a worker close defers platform proof to assembly");
    let non_worker = validate_risk_close_proofs_with_base_and_target_and_cache(
        &task,
        &changed,
        dir.path(),
        dir.path(),
        Some(&expected_base),
        None,
        BuildProofs::Required,
        "macOS",
        &mut cache,
    )
    .expect_err("a non-worker close still needs its platform proof");
    assert!(non_worker.contains("platform_proof receipt is incomplete"), "{non_worker}");
    assert!(
        non_worker.contains("task action=notes id=cas-4cbb-close note_type=platform_proof"),
        "{non_worker}"
    );
}

#[test]
fn assembly_proof_line_takes_the_latest_passing_epic_proof() {
    let notes = "[2026-09-24 10:00] PROGRESS ASSEMBLY_PROOF: head=aaa result=FAIL\n\
                     [2026-09-24 11:00] PROGRESS ASSEMBLY_PROOF: head=bbb result=PASS command=cargo nextest run -p cas\n\
                     [2026-09-24 12:00] PROGRESS unrelated note";
    assert_eq!(
        assembly_proof_line(notes).as_deref(),
        Some("ASSEMBLY_PROOF: head=bbb result=PASS command=cargo nextest run -p cas")
    );
    assert_eq!(assembly_proof_line("no proof here"), None);
    assert_eq!(assembly_proof_line("ASSEMBLY_PROOF: head=aaa result=PASS\nASSEMBLY_PROOF: head=aaa result=FAIL"), None);
    assert_eq!(assembly_proof_line("ASSEMBLY_PROOF: head=aaa result=PASSING"), None);
}

/// cas-a9a1: a worker's proof run without SCOPED_PROOF_BASE records the
/// base it measured, which need not be the one the gate derives from the
/// task's delivery window. A receipt that names the delivered tip and
/// covers every required target closes; one for another tip, or missing a
/// target, still does not.
#[test]
fn scoped_proof_for_the_delivered_tip_closes_whatever_base_it_measured() {
    let dir = scoped_proof_fixture();
    initialize_scoped_proof_git_fixture(dir.path());
    let head = String::from_utf8(
        crate::bounded_process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let expected_base = "e".repeat(40);
    let other_base = "f".repeat(40);
    let changed = vec!["cas-cli/src/mcp/tools/service/factory_ops.rs".to_string()];
    let mut task = Task::new("cas-a9a1-proof".into(), "proof without base".into());

    // The runner's line: its own base, plus the tip it proved.
    task.notes = format!(
        "[2026-09-24] 📝 PROGRESS SCOPED_PROOF: targets=lib:factory_ops,test:factory_mcp_ops_test result=PASS base={other_base} head={head}"
    );
    validate_risk_close_proofs_with_base_and_head(
        &task,
        &changed,
        dir.path(),
        Some(&expected_base),
        Some(&head),
    )
    .expect("a complete receipt for the delivered tip closes on any measured base");

    // No base at all ("base None") is fine too when the tip matches.
    task.notes = format!(
        "[2026-09-24] 📝 PROGRESS SCOPED_PROOF: targets=lib:factory_ops,test:factory_mcp_ops_test result=PASS head={}",
        &head[..12]
    );
    validate_risk_close_proofs_with_base_and_head(
        &task,
        &changed,
        dir.path(),
        Some(&expected_base),
        Some(&head),
    )
    .expect("an abbreviated head that resolves to the delivered tip closes");

    // Another tip does not.
    task.notes = format!(
        "[2026-09-24] 📝 PROGRESS SCOPED_PROOF: targets=lib:factory_ops,test:factory_mcp_ops_test result=PASS base={other_base} head={}",
        "0".repeat(40)
    );
    let error = validate_risk_close_proofs_with_base_and_head(
        &task,
        &changed,
        dir.path(),
        Some(&expected_base),
        Some(&head),
    )
    .expect_err("a receipt for another tip must not stand in for this delivery");
    assert!(error.contains(&expected_base), "{error}");

    // The delivered tip with a missing target does not either.
    task.notes = format!(
        "[2026-09-24] 📝 PROGRESS SCOPED_PROOF: targets=lib:factory_ops result=PASS base={other_base} head={head}"
    );
    assert!(
        validate_risk_close_proofs_with_base_and_head(
            &task,
            &changed,
            dir.path(),
            Some(&expected_base),
            Some(&head),
        )
        .is_err(),
        "the delivered tip must still cover every required target"
    );
}

#[test]
fn scoped_proof_close_requires_archive_guardrail_for_changed_test() {
    let dir = tempfile::tempdir().unwrap();
    let test = dir.path().join("cas-cli/tests/factory_mcp_ops_test.rs");
    let archive = dir
        .path()
        .join("cas-cli/tests/builtin_archive_portability_test.rs");
    std::fs::create_dir_all(test.parent().unwrap()).unwrap();
    std::fs::write(test, "#[test] fn factory_ops_contract() {}\n").unwrap();
    std::fs::write(archive, "#[test] fn archive_contract() {}\n").unwrap();
    let task = Task::new("cas-archive-proof".into(), "archive proof".into());
    let changed = vec!["cas-cli/tests/factory_mcp_ops_test.rs".to_string()];
    let error = validate_risk_close_proofs(&task, &changed, dir.path())
        .expect_err("archive guardrail must be named in the proof");
    assert!(error.contains("builtin_archive_portability_test"), "{error}");
    assert!(error.contains("factory_mcp_ops_test"), "{error}");
}
