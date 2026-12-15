use super::{
    apply_no_code_close_proof, delivery_audit_text_is_portable,
    negative_result_missing_receipts, no_code_close_proof, request_changes_role_gate,
    tmpfs_receipt_path_in_close_reason, validate_completion_artifact_path,
    validate_negative_result_reference,
};

#[test]
fn receipt_audit_text_rejects_paths_secrets_and_payload_controls() {
    assert!(delivery_audit_text_is_portable(
        "proof:serialized-workspace-1"
    ));
    assert!(delivery_audit_text_is_portable(
        "bounded delivery scope without local paths"
    ));
    assert!(!delivery_audit_text_is_portable(
        "proof stored at /home/alice/proof.json"
    ));
    assert!(!delivery_audit_text_is_portable(
        "proof stored at C:\\Users\\alice\\proof.json"
    ));
    assert!(!delivery_audit_text_is_portable("token=secret-value"));
    assert!(!delivery_audit_text_is_portable("ghp_secret-shaped"));
    assert!(!delivery_audit_text_is_portable("payload\nsecond line"));
}

#[test]
fn cas525c_no_code_close_requires_proof_and_rejects_committed_code() {
    assert_eq!(
        no_code_close_proof(
            "cas-ops",
            Some("no-code"),
            Some("artifact:firebase-remediation-2026-08-12"),
            false,
        )
        .unwrap(),
        Some("artifact:firebase-remediation-2026-08-12")
    );
    let _ = no_code_close_proof("cas-ops", Some("no-code"), None, false)
            .unwrap_err();
    let absolute = no_code_close_proof(
        "cas-ops",
        Some("no-code"),
        Some("proof at /home/alice/report.json"),
        false,
    )
    .unwrap_err();
    assert!(absolute.contains("local absolute path"));
    assert!(!absolute.contains("secret-shaped"));
    let secret = no_code_close_proof(
        "cas-ops",
        Some("no-code"),
        Some("token=secret-value"),
        false,
    )
    .unwrap_err();
    assert!(secret.contains("secret-shaped"));
    assert!(!secret.contains("absolute path"));
    let _ = no_code_close_proof(
            "cas-ops",
            Some("no-code"),
            Some("artifact:firebase-remediation-2026-08-12"),
            true,
        )
        .unwrap_err();
}

#[test]
fn inline_external_ref_is_accepted_and_persisted_without_prior_update_cas_102c() {
    let mut task = cas_types::Task::new("cas-ops".into(), "refunds".into());
    task.execution_note = Some("no-code".into());
    assert!(task.external_ref.is_none());

    apply_no_code_close_proof(
        &mut task,
        Some("80a8d559d docs/release-notes/refunds.md"),
        false,
    )
    .unwrap();

    assert_eq!(
        task.external_ref.as_deref(),
        Some("80a8d559d docs/release-notes/refunds.md")
    );
}

#[test]
fn only_a_supervisor_can_request_changes_on_awaiting_merge_work() {
    let worker_error = request_changes_role_gate(false, "cas-7484")
        .expect_err("a worker must not escape awaiting_merge by rejecting itself");

    assert!(worker_error.contains("cas-7484"));
    request_changes_role_gate(true, "cas-7484").unwrap();
}

#[test]
fn close_reason_names_tmpfs_proof_path_without_scanning_discussion() {
    assert_eq!(
        tmpfs_receipt_path_in_close_reason("Proof: /tmp/cas-4060-test.exit passed", None),
        Some("/tmp/cas-4060-test.exit".to_string())
    );
    assert_eq!(
        tmpfs_receipt_path_in_close_reason(
            "See (/private/tmp/cas-proof.json) for output",
            None
        ),
        Some("/private/tmp/cas-proof.json".to_string())
    );
    assert_eq!(
        tmpfs_receipt_path_in_close_reason("This task discusses /tmp storage policy", None),
        None
    );
}

/// cas-8a9e: the measured false positive. Closing cas-647c was rejected
/// because its reason explained *why* the new temp-skip rule is narrow —
/// "every TestEnvGuard fixture HOME is a /tmp/.tmpXXXX directory" — while
/// citing its actual proof under the durable artifacts root. Nothing on
/// tmpfs was ever offered as evidence; the gate matched prose.
#[test]
fn a_tmp_path_discussed_in_prose_passes_when_durable_proof_is_cited_cas_8a9e() {
    let artifacts_root = std::path::Path::new("/home/u/.cas/artifacts");
    let reason = "Merged as df0e8550. Durable acceptance evidence: \
             /home/u/.cas/artifacts/cas-647c/acceptance-demo.md. A blanket system-temp rule was \
             tried and rejected, because every TestEnvGuard fixture HOME is itself a \
             `/tmp/.tmpXXXX` directory; that rule would have disabled registration suite-wide.";

    assert_eq!(
        tmpfs_receipt_path_in_close_reason(reason, Some(artifacts_root)),
        None,
        "a path inside explanatory prose is not a cited receipt"
    );
}

/// The guard's whole point survives: a receipt genuinely cited from tmpfs
/// is rejected even when the same reason also names a durable artifact, so
/// a worker cannot launder an ephemeral proof past the gate by mentioning
/// artifacts_root somewhere else in the text.
#[test]
fn a_receipt_cited_from_tmpfs_is_rejected_even_beside_a_durable_artifact_cas_8a9e() {
    let artifacts_root = std::path::Path::new("/home/u/.cas/artifacts");

    assert_eq!(
        tmpfs_receipt_path_in_close_reason(
            "Notes at /home/u/.cas/artifacts/cas-8a9e/notes.md; full transcript saved to \
                 /tmp/run-8a9e.log for the record.",
            Some(artifacts_root),
        ),
        Some("/tmp/run-8a9e.log".to_string())
    );
    // Sentence punctuation must not end up inside the quoted path, or the
    // operator cannot tell what the gate is actually complaining about.
    assert_eq!(
        tmpfs_receipt_path_in_close_reason(
            "Notes at /home/u/.cas/artifacts/cas-8a9e/notes.md; transcript saved to \
                 /tmp/run-8a9e.log.",
            Some(artifacts_root),
        ),
        Some("/tmp/run-8a9e.log".to_string())
    );
    // A bare path opening a bullet reads as a citation, not as prose.
    assert_eq!(
        tmpfs_receipt_path_in_close_reason(
            "Evidence:\n- /home/u/.cas/artifacts/cas-8a9e/demo.md\n- /tmp/scratch-run.json",
            Some(artifacts_root),
        ),
        Some("/tmp/scratch-run.json".to_string())
    );
}

/// With no durable artifact cited anywhere, a tmpfs path is the only
/// evidence on offer, whatever the prose around it claims.
#[test]
fn a_tmp_path_is_rejected_when_the_reason_cites_no_durable_artifact_cas_8a9e() {
    assert_eq!(
        tmpfs_receipt_path_in_close_reason(
            "Ran the demo under an isolated HOME at /tmp/tmp.abc123 and it behaved correctly.",
            Some(std::path::Path::new("/home/u/.cas/artifacts")),
        ),
        Some("/tmp/tmp.abc123".to_string())
    );
}

/// The durable citation is recognised through the configured root as well
/// as the conventional `~/.cas/artifacts/` spelling.
#[test]
fn durable_citation_is_recognised_by_configured_root_and_convention_cas_8a9e() {
    let configured = std::path::Path::new("/mnt/durable/cas-artifacts");
    let prose = "every fixture HOME is a /tmp/.tmpXXXX directory";

    assert_eq!(
        tmpfs_receipt_path_in_close_reason(
            &format!("Evidence: /mnt/durable/cas-artifacts/cas-8a9e/demo.md. {prose}"),
            Some(configured),
        ),
        None
    );
    assert_eq!(
        tmpfs_receipt_path_in_close_reason(
            &format!("Evidence: ~/.cas/artifacts/cas-8a9e/demo.md. {prose}"),
            None,
        ),
        None
    );
    // The configured root must actually contain the cited path.
    assert_eq!(
        tmpfs_receipt_path_in_close_reason(
            &format!("Evidence: /mnt/durable/cas-artifacts-elsewhere/demo.md. {prose}"),
            Some(configured),
        ),
        Some("/tmp/.tmpXXXX".to_string())
    );
}

#[test]
fn completion_artifact_path_is_scoped_to_the_configured_task_directory() {
    let cas_root = tempfile::tempdir().unwrap();
    let artifacts_root = cas_root.path().join("artifacts");
    let task_id = "cas-artifact";
    let artifact = artifacts_root.join(task_id).join("proof.json");
    std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
    std::fs::write(&artifact, "durable proof").unwrap();
    std::fs::create_dir_all(artifacts_root.join("cas-other")).unwrap();
    std::fs::write(
        cas_root.path().join("config.toml"),
        format!(
            "[factory]\nartifacts_root = {:?}\n",
            artifacts_root.display().to_string()
        ),
    )
    .unwrap();

    validate_completion_artifact_path(cas_root.path(), task_id, artifact.to_str().unwrap())
        .expect("an existing task-owned artifact is durable receipt metadata");

    let wrong_task = artifacts_root.join("cas-other");
    let _ = validate_completion_artifact_path(
            cas_root.path(),
            task_id,
            wrong_task.to_str().unwrap(),
        )
        .expect_err("another task's artifact must not become this receipt's proof");

    let tmpfs_artifact = tempfile::NamedTempFile::new().unwrap();
    let _ = validate_completion_artifact_path(
            cas_root.path(),
            task_id,
            tmpfs_artifact.path().to_str().unwrap(),
        )
        .expect_err("an existing tmpfs file is not durable task receipt metadata");
}

#[test]
fn completion_evidence_is_project_scoped_and_legacy_stays_readable_cas_6ebf() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().join("artifacts");
    let a = temp.path().join("one/project/.cas");
    let b = temp.path().join("two/project/.cas");
    for root in [&a, &b] {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(
            root.join("config.toml"),
            format!(
                "[factory]\nartifacts_root = {:?}\n",
                base.display().to_string()
            ),
        )
        .unwrap();
    }
    let a_dirs = crate::config::factory_task_artifact_dirs(&a, &base, "cas-a4b1");
    let b_dirs = crate::config::factory_task_artifact_dirs(&b, &base, "cas-a4b1");
    for dir in [&a_dirs[0], &b_dirs[0], &a_dirs[1]] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("proof.md"), "proof").unwrap();
    }
    let path = |dir: &std::path::Path| dir.join("proof.md").display().to_string();
    validate_completion_artifact_path(&a, "cas-a4b1", &path(&a_dirs[0])).unwrap();
    validate_completion_artifact_path(&b, "cas-a4b1", &path(&b_dirs[0])).unwrap();
    assert!(validate_completion_artifact_path(&a, "cas-a4b1", &path(&b_dirs[0])).is_err());
    assert!(validate_completion_artifact_path(&b, "cas-a4b1", &path(&a_dirs[0])).is_err());
    validate_completion_artifact_path(&a, "cas-a4b1", &path(&a_dirs[1])).unwrap();
}

#[test]
fn negative_result_receipts_name_every_missing_field() {
    let req = crate::mcp::tools::TaskCloseRequest {
        no_delivery: None,
        stranded_branch_override: None,
        id: "cas-negative".to_string(),
        reason: None,
        supervisor_override: None,
        search_manifest: None,
        commit_receipt: None,
    };
    let negative_result = crate::mcp::tools::NegativeResultCloseRequest {
        artifact_path: None,
        reference: None,
    };
    assert_eq!(
        negative_result_missing_receipts(&req, &negative_result),
        vec![
            "negative_result_artifact_path",
            "negative_result_reference",
            "reason (the supervisor decision rationale)",
        ]
    );
}

#[test]
fn negative_result_reference_accepts_pr_or_branch_but_not_arbitrary_text() {
    validate_negative_result_reference("https://github.com/pippenz/cas/pull/242").unwrap();
    validate_negative_result_reference("branch:factory/test-agent").unwrap();
    validate_negative_result_reference("factory/test-agent").unwrap();
    assert!(validate_negative_result_reference("not a delivery reference").is_err());
}
