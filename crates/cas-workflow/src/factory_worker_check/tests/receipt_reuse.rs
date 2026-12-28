//! Receipt reuse across later heads, target merges and delivered trees.

use super::*;

/// cas-2bdf: merging the moved target into a parked delivery voided its
/// receipt, because the target's own commits counted as untested change.
/// Against the target only the merge resolution counts, and a resolution
/// confined to generated files keeps the receipt.
#[test]
fn target_merge_with_generated_resolution_keeps_receipt_cas_2bdf() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"cas\"\nversion = \"0.1.0\"\n").unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("hub-web/dist")).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "pub fn a() {}\n#[test] fn cached() { a(); }\n").unwrap();
    std::fs::write(repo.join("hub-web/dist/app.js"), "base\n").unwrap();
    fixture_commit_as(&repo, "base");
    git(&repo, &["branch", "lane"]).unwrap();
    let origin = dir.path().join("origin.git");
    git(dir.path(), &["init", "-q", "--bare", origin.to_str().unwrap()]).unwrap();
    git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]).unwrap();
    git(&repo, &["push", "-q", "origin", "lane"]).unwrap();
    git(&repo, &["checkout", "-qb", "delivery"]).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "pub fn a() { let _ = 1; }\n#[test] fn cached() { a(); }\n").unwrap();
    std::fs::write(repo.join("hub-web/dist/app.js"), "mine\n").unwrap();
    fixture_commit_as(&repo, "delivery");
    let receipt_head = fixture_head(&repo);
    let identity = stability::Identity::exact("src/lib.rs", "cached");
    record_rust_pass_for_tests(&root, &repo, &receipt_head, "cas", "test(cached)", Some(stability::Proof {
        runner: "nextest".into(), tests: vec![identity.clone()], consecutive_passes: 5, elapsed_ms: 0,
        inactive: Vec::new(),
    }));

    git(&repo, &["checkout", "-q", "lane"]).unwrap();
    std::fs::write(repo.join("src/other.rs"), "pub fn b() {}\n").unwrap();
    std::fs::write(repo.join("hub-web/dist/app.js"), "theirs\n").unwrap();
    fixture_commit_as(&repo, "target moved");
    git(&repo, &["push", "-q", "origin", "lane"]).unwrap();
    git(&repo, &["checkout", "-q", "delivery"]).unwrap();
    // cas-a376: pin the identity. On a runner without one, git refuses the
    // merge before starting it, the resolution commits as a plain commit,
    // and the receipt is voided by the fixture, not the code under test.
    assert!(git(&repo, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "merge", "-q", "lane"]).is_err());
    assert!(repo.join(".git/MERGE_HEAD").exists(), "the fixture merge must stop at its conflict");
    std::fs::write(repo.join("hub-web/dist/app.js"), "regenerated\n").unwrap();
    fixture_commit_as(&repo, "merge lane");
    let delivered = fixture_head(&repo);

    assert!(passing_test_receipts(&root, &repo, &delivered).is_empty());
    assert_eq!(PassingTests::new(&root, &repo, &delivered).with_target("lane").receipts().len(), 1);
    assert!(stability::missing(&PassingTests::new(&root, &repo, &delivered).with_target("lane"), &[identity.clone()]).is_empty());

    // A Rust conflict resolved by taking one side whole leaves no
    // resolution diff, but it is still untested code.
    git(&repo, &["checkout", "-q", "lane"]).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "pub fn a() { let _ = 2; }\n#[test] fn cached() { a(); }\n").unwrap();
    fixture_commit_as(&repo, "target rewrites the delivered function");
    git(&repo, &["push", "-q", "origin", "lane"]).unwrap();
    git(&repo, &["checkout", "-q", "delivery"]).unwrap();
    git(&repo, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "merge", "-q", "-X", "theirs", "lane", "-m", "take theirs"]).unwrap();
    let theirs = fixture_head(&repo);
    assert!(PassingTests::new(&root, &repo, &theirs).with_target("lane").receipts().is_empty());
    assert_eq!(stability::missing(&PassingTests::new(&root, &repo, &theirs).with_target("lane"), &[identity.clone()]), vec![identity]);

    // cas-6d79: any agent can move the shared local target ref. Pointed at
    // an unpublished commit, it must not pass that commit off as target work.
    record_passing_test_for_tests(&root, &repo, &theirs, "cas", "test(cached)");
    git(&repo, &["checkout", "-qb", "smuggle", "lane"]).unwrap();
    std::fs::write(repo.join("src/smuggled.rs"), "pub fn s() {}\n").unwrap();
    fixture_commit_as(&repo, "unpublished change");
    git(&repo, &["branch", "-f", "lane", "smuggle"]).unwrap();
    git(&repo, &["checkout", "-q", "delivery"]).unwrap();
    git(&repo, &["-c", "user.name=Test", "-c", "user.email=test@example.com", "merge", "-q", "lane", "-m", "merge moved lane"]).unwrap();
    let smuggled = fixture_head(&repo);
    assert!(PassingTests::new(&root, &repo, &smuggled).with_target("lane").receipts().is_empty());
}

#[test]
fn ancestor_test_receipt_uses_delivered_manifest_after_head_switch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    std::fs::write(
        repo.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/widget\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(repo.join("crates/widget/assets")).unwrap();
    std::fs::write(
        repo.join("crates/widget/Cargo.toml"),
        "[package]\nname = \"cas\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(repo.join("crates/widget/assets/theme.brief.md"), "old\n").unwrap();
    fixture_commit_as(&repo, "workspace fixture");
    let receipt_head = fixture_head(&repo);
    record_passing_test_for_tests(&root, &repo, &receipt_head, "cas", "test(cached)");

    std::fs::write(repo.join("crates/widget/assets/theme.brief.md"), "new\n").unwrap();
    fixture_commit_as(&repo, "delivered asset");
    let delivered_head = fixture_head(&repo);
    std::fs::remove_file(repo.join("crates/widget/Cargo.toml")).unwrap();
    fixture_commit_as(&repo, "later manifest removal");
    let later_head = fixture_head(&repo);
    git(&repo, &["checkout", "--detach", &later_head]).unwrap();
    assert_ne!(fixture_head(&repo), delivered_head, "the worktree must be on a later HEAD");

    assert!(
        passing_test_receipts(&root, &repo, &delivered_head).is_empty(),
        "the delivered tree still has a crate manifest, so its changed asset invalidates the old test receipt"
    );
}

#[test]
fn ancestor_test_receipt_ignores_same_basename_outside_delivered_include_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    std::fs::create_dir_all(repo.join("crates/widget/src")).unwrap();
    std::fs::write(
        repo.join("crates/widget/Cargo.toml"),
        "[package]\nname = \"cas\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(repo.join("docs/maintenance")).unwrap();
    std::fs::create_dir_all(repo.join("docs/release")).unwrap();
    std::fs::write(
        repo.join("docs/maintenance/update-managed-files.brief.md"),
        "maintenance\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("docs/release/update-managed-files.brief.md"),
        "release v1\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("crates/widget/src/lib.rs"),
        "const MAINTENANCE: &str = include_str!(\"../../../docs/maintenance/update-managed-files.brief.md\");\n",
    )
    .unwrap();
    fixture_commit_as(&repo, "include fixture");
    let receipt_head = fixture_head(&repo);
    record_passing_test_for_tests(&root, &repo, &receipt_head, "cas", "test(cached)");

    std::fs::write(
        repo.join("docs/release/update-managed-files.brief.md"),
        "release v2\n",
    )
    .unwrap();
    fixture_commit_as(&repo, "unreferenced same-name asset");
    let delivered_head = fixture_head(&repo);
    std::fs::write(repo.join("docs/release/update-managed-files.brief.md"), "release v3").unwrap();
    fixture_commit_as(&repo, "another docs-only change");
    let docs = fixture_head(&repo);
    std::fs::write(
        repo.join("docs/maintenance/update-managed-files.brief.md"),
        "maintenance v2\n",
    )
    .unwrap();
    fixture_commit_as(&repo, "referenced asset change");
    let referenced_head = fixture_head(&repo);
    assert!(
        passing_test_receipts(&root, &repo, &referenced_head).is_empty(),
        "a change to the exact included repo-relative path invalidates the old test receipt"
    );
    std::fs::write(
        repo.join("crates/widget/src/lib.rs"),
        "const MAINTENANCE: &str = include_str!(\"../../../docs/maintenance/update-managed-files.brief.md\");\nconst RELEASE: &str = include_str!(\"../../../docs/release/update-managed-files.brief.md\");\n",
    )
    .unwrap();
    fixture_commit_as(&repo, "later include change");
    let later_head = fixture_head(&repo);
    git(&repo, &["checkout", "--detach", &later_head]).unwrap();
    assert_ne!(fixture_head(&repo), delivered_head, "the worktree must be on a later HEAD");

    let selection = TargetedTest { package: "cas".into(), harness: None, filter: "test(cached)".into() };
    let log = test_receipt_path(&root, &repo.canonicalize().unwrap(), &receipt_head, &selection).with_extension("log");
    assert_eq!(
        passing_test_receipts(&root, &repo, &delivered_head),
        [format!(
            "test: PASS {receipt_head} cas --lib test(cached) 1 [selected log: {}] rebound from {receipt_head} to {delivered_head}", log.display()
        )],
        "the delivered source refers to a different repo-relative path with the same basename"
    );
    let synced = PassingTests::new(&root, &repo, &docs).portable();
    assert_eq!(synced.len(), 1);
    let retry = Selection::parse(&["nextest", "run", "-p", "cas", "--lib", "-E", "test(=cached)"].map(str::to_owned)).unwrap();
    update_withdrawals(&root, &repo.canonicalize().unwrap(), &delivered_head, &[retry], None).unwrap();
    assert!(PassingTests::new(&root, &repo, &docs).with_synced(&synced).records().is_empty());
}

/// GH #2288: cas-e705's five-pass proof was refused at a descendant that
/// added only the documentation fragments the close gate itself asks for.
/// A fragment a Rust source names is still an input, and the refusal
/// names the receipt and the path that voided it.
#[test]
fn stability_proof_carries_across_close_doc_fragments_gh_2288() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    let write = |path: &str, body: &str| {
        std::fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
        std::fs::write(repo.join(path), body).unwrap();
    };
    let embedded = "docs/qa/bug-families/embedded.yaml";
    write("cas-cli/Cargo.toml", "[package]\nname = \"cas\"\nversion = \"0.1.0\"\n");
    write("cas-cli/src/lib.rs", &format!("const FAMILY: &str = include_str!(\"../../{embedded}\");\n#[test] fn keeper() {{}}\n"));
    write(embedded, "tasks: [cas-old]\n");
    fixture_commit_as(&repo, "keeper");
    let tested = fixture_head(&repo);
    let keeper = stability::Identity::exact("cas-cli/src/lib.rs", "keeper");
    stability::record(&root, &repo, &tested, stability::Proof {
        runner: "nextest".into(), tests: vec![keeper.clone()], consecutive_passes: 5, elapsed_ms: 0, inactive: Vec::new(),
    }).unwrap();

    write("changelog.d/cas-e705.md", "### Fixed\n\n- Recovery.\n");
    write("docs/product-overview.d/cas-e705.md", "Recovery.\n");
    write("docs/qa/bug-families/historical-g70-error-recovery.yaml", "tasks: [cas-e705]\n");
    fixture_commit_as(&repo, "docs(cas-e705): fragments");
    let documented = fixture_head(&repo);
    assert!(stability::missing(&PassingTests::new(&root, &repo, &documented), &[keeper.clone()]).is_empty());

    write(embedded, "tasks: [cas-new]\n");
    fixture_commit_as(&repo, "docs: embedded family");
    let voided = fixture_head(&repo);
    // A proof at a commit the tip does not descend from never carries.
    git(&repo, &["checkout", "--detach", &tested]).unwrap();
    write("notes.txt", "sibling\n");
    fixture_commit_as(&repo, "sibling");
    let sibling = fixture_head(&repo);
    stability::record(&root, &repo, &sibling, stability::Proof {
        runner: "nextest".into(), tests: vec![keeper.clone()], consecutive_passes: 5, elapsed_ms: 0, inactive: Vec::new(),
    }).unwrap();
    let passing = PassingTests::new(&root, &repo, &voided);
    assert_eq!(stability::missing(&passing, &[keeper.clone()]), [keeper.clone()]);
    let mut refused = vec![(tested, Some(vec![embedded.to_owned()])), (sibling, None)];
    refused.sort();
    assert_eq!(stability::invalidated(&passing, &[keeper]), refused);
}

#[test]
fn ancestor_test_receipt_git_processes_are_bounded_by_close_cas_27f8() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    for index in 0..12 {
        std::fs::write(
            repo.join(format!("src/source-{index}.rs")),
            "const GUIDE: &str = include_str!(\"guide.data\");\n",
        )
        .unwrap();
    }
    fixture_commit_as(&repo, "Rust source candidates");
    let receipt_head = fixture_head(&repo);
    record_passing_test_for_tests(&root, &repo, &receipt_head, "cas", "test(cached)");

    for index in 0..12 {
        let asset = repo.join(format!("docs/deep/section-{index}/guide.data"));
        std::fs::create_dir_all(asset.parent().unwrap()).unwrap();
        std::fs::write(asset, "guide\n").unwrap();
    }
    fixture_commit_as(&repo, "unreferenced assets");
    let delivered_head = fixture_head(&repo);

    let trace = dir.path().join("git-trace2.jsonl");
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("GIT_TRACE2_EVENT", &trace);
    let receipts = passing_test_receipts(&root, &repo, &delivered_head);
    drop(env);

    assert_eq!(receipts.len(), 1, "unreferenced files should retain the receipt");
    let starts = std::fs::read_to_string(trace)
        .unwrap()
        .lines()
        .filter(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .is_ok_and(|event| event["event"] == "start")
        })
        .count();
    assert!(
        starts <= 5,
        "one close should use a bounded Git process count for many directories and source candidates; observed {starts}"
    );
}

#[test]
fn ancestor_test_receipt_matches_nested_manifest_relative_include_cas_27f8() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    std::fs::write(
        repo.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/nested/widget\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(repo.join("crates/nested/widget/src")).unwrap();
    std::fs::write(
        repo.join("crates/nested/widget/Cargo.toml"),
        "[package]\nname = \"widget\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(repo.join("docs/assets")).unwrap();
    std::fs::write(repo.join("docs/assets/guide.md"), "old guide\n").unwrap();
    std::fs::write(
        repo.join("crates/nested/widget/src/lib.rs"),
        "const GUIDE: &str = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../../docs/assets/\", \"guide.md\"));\n",
    )
    .unwrap();
    fixture_commit_as(&repo, "nested include fixture");
    let receipt_head = fixture_head(&repo);
    record_passing_test_for_tests(&root, &repo, &receipt_head, "widget", "test(cached)");

    std::fs::write(repo.join("docs/assets/guide.md"), "updated guide\n").unwrap();
    fixture_commit_as(&repo, "included manifest-relative asset");
    let delivered_head = fixture_head(&repo);

    assert!(
        passing_test_receipts(&root, &repo, &delivered_head).is_empty(),
        "a nested CARGO_MANIFEST_DIR-relative include resolves to its repo-relative asset"
    );
}

#[test]
fn ancestor_test_receipt_runtime_read_keeps_the_old_path_match_floor_cas_27f8() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".cas");
    let repo = root.join("worktrees/worker");
    fixture_commit(&repo);
    std::fs::create_dir_all(repo.join("cas-cli/tests")).unwrap();
    std::fs::write(
        repo.join("cas-cli/Cargo.toml"),
        "[package]\nname = \"cas\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(repo.join(".markdownlint-cli2.jsonc"), "old rules\n").unwrap();
    std::fs::write(
        repo.join("cas-cli/tests/release_report_test.rs"),
        "fn read_rules() { let _ = std::fs::read_to_string(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../.markdownlint-cli2.jsonc\")); }\n",
    )
    .unwrap();
    fixture_commit_as(&repo, "runtime-read fixture");
    let receipt_head = fixture_head(&repo);
    record_passing_test_for_tests(&root, &repo, &receipt_head, "cas", "test(cached)");

    std::fs::write(repo.join(".markdownlint-cli2.jsonc"), "updated rules\n").unwrap();
    fixture_commit_as(&repo, "runtime-read config change");
    let delivered_head = fixture_head(&repo);

    assert!(
        passing_test_receipts(&root, &repo, &delivered_head).is_empty(),
        "a runtime read of a nonstandard extension still invalidates the ancestor test receipt"
    );
}

#[test]
fn ancestor_test_receipt_reads_cat_file_while_writing_large_batches_cas_27f8() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    const TEST: &str = "factory_worker_check::tests::receipt_reuse::ancestor_test_receipt_reads_cat_file_while_writing_large_batches_cas_27f8";
    const REPO: &str = "CAS_27F8_BATCH_REPO";
    const HEAD: &str = "CAS_27F8_BATCH_HEAD";
    if let (Some(repo), Some(head)) = (std::env::var_os(REPO), std::env::var_os(HEAD)) {
        let repo = PathBuf::from(repo);
        let tree = DeliveredTree::load(&repo, head.to_str().unwrap()).unwrap();
        assert_eq!(tree.rust_sources(&repo).unwrap().len(), 3_500);
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fixture_commit(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    for index in 0..3_500 {
        std::fs::write(
            repo.join(format!("src/source-{index}.rs")),
            "pub const SOURCE: u8 = 1;\n",
        )
        .unwrap();
    }
    fixture_commit_as(&repo, "large source batch");
    let head = fixture_head(&repo);

    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(REPO, &repo)
        .env(HEAD, head)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "large cat-file batch child failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("1 passed; 0 failed"), "{stdout}");
            break;
        }
        if started.elapsed() >= Duration::from_secs(15) {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!(
                "cat-file batch blocked before completing 3,500 sources:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(unix)]
#[test]
fn portable_receipts_preserve_relative_stability_and_widened_claims_cas_b674() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let producer = dir.path().join("producer");
    let producer_root = dir.path().join("producer-store");
    fixture_commit(&producer);
    std::fs::create_dir(producer.join("src")).unwrap();
    std::fs::write(producer.join("Cargo.toml"), "[package]\nname='fixture'\nversion='0.1.0'\n").unwrap();
    std::fs::write(producer.join("src/lib.rs"), "#[test] fn owned() {}\n").unwrap();
    fixture_commit_as(&producer, "proof inputs");
    let head = fixture_head(&producer);
    let identity = stability::Identity::exact("src/lib.rs", "owned");
    let scope = widened::Scope::Crate("fixture".into());
    stability::record(&producer_root, &producer, &head, stability::Proof {
        runner:"nextest".into(), tests:vec![identity.clone()], consecutive_passes:5, elapsed_ms:42,
        inactive: Vec::new(),
    }).unwrap();
    assert!(widened::record(&producer_root, &producer, &head, widened::Proof {
        runner:"nextest".into(), scope:scope.clone(), reason:"unclassified input".into(), configs: Default::default(),
    }, 1).is_err());
    record_widened_crate_pass_for_tests(&producer_root, &producer, &head, "fixture");
    record_passing_test_with_log_for_tests(&producer_root, &producer, &head, "fixture", "test(owned)");
    let mut task = cas_types::Task::new("cas-portable".into(), "Portable proof".into());
    task.deliverables.test_receipts = PassingTests::new(&producer_root, &producer, &head).portable();
    assert_eq!(task.deliverables.test_receipts.len(), 3);
    let wire = serde_json::to_vec(&task).unwrap();
    let task: cas_types::Task = serde_json::from_slice(&wire).unwrap();
    assert_eq!(task.deliverables.test_receipts.len(), 3);
    let owner = dir.path().join("owner");
    git(dir.path(), &["clone", "-q", producer.to_str().unwrap(), owner.to_str().unwrap()]).unwrap();
    let owner_root = dir.path().join("owner-store");
    let passing = PassingTests::new(&owner_root, &owner, &head).with_synced(&task.deliverables.test_receipts);
    assert!(stability::missing(&passing, &[identity.clone()]).is_empty());
    assert!(widened::missing(&passing, &[scope.clone()], &Default::default()).is_empty());
    assert_eq!(passing.packages(), ["fixture"]);
    let mut relabeled = task.deliverables.test_receipts.clone();
    let proof = relabeled.iter_mut().find_map(|row| row.widened.as_mut()).unwrap();
    proof["scope"]["Crate"] = "other".into();
    let imported = PassingTests::new(&owner_root, &owner, &head).with_synced(&relabeled);
    assert!(!widened::missing(&imported, &[widened::Scope::Crate("other".into())], &Default::default()).is_empty());
    // Worker-authored proof is scoped to the immutable Git inputs, and
    // neither relative traversal nor fewer than five passes grants credit.
    let mut changed = serde_json::to_value(&task).unwrap();
    for receipt in changed["deliverables"]["test_receipts"].as_array_mut().unwrap() {
        if receipt.get("stability").is_some() {
            receipt["stability"]["tests"][0]["path"] = "../outside.rs".into();
            receipt["stability"]["consecutive_passes"] = 4.into();
        }
    }
    let changed: cas_types::Task = serde_json::from_value(changed).unwrap();
    let refused = PassingTests::new(&owner_root, &owner, &head).with_synced(&changed.deliverables.test_receipts);
    assert_eq!(stability::missing(&refused, &[identity.clone()]), [identity.clone()]);
    std::fs::write(owner.join("src/lib.rs"), "#[test] fn owned() { assert!(false); }\n").unwrap();
    fixture_commit_as(&owner, "changed input");
    let new_head = fixture_head(&owner);
    let mut rebound = task.deliverables.test_receipts;
    for receipt in &mut rebound { receipt.head = new_head.clone(); }
    let refused = PassingTests::new(&owner_root, &owner, &new_head).with_synced(&rebound);
    assert!(refused.packages().is_empty());
    assert_eq!(stability::missing(&refused, &[identity.clone()]), [identity]);
    assert_eq!(widened::missing(&refused, &[scope.clone()], &Default::default()), [scope]);
}
