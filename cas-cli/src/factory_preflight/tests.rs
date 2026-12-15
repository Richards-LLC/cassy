use super::*;

fn receipt(harness: Harness, version: &str) -> HarnessConformanceReceipt {
    HarnessConformanceReceipt {
        schema_version: 1,
        receipt_id: format!("{}-{version}", harness_name(harness)),
        harness,
        route: None,
        serving_identity: None,
        harness_version: version.to_string(),
        observed_default_harness_version: Some(version.to_string()),
        validated_at: "2026-07-30".to_string(),
        result: ConformanceStatus::Pass,
        checklist: vec![cas_pty::ConformanceCheck {
            id: "required".to_string(),
            required: true,
            status: ConformanceStatus::Pass,
            evidence_refs: vec!["evidence".to_string()],
            detail: "passed".to_string(),
        }],
        evidence: vec![cas_pty::ConformanceEvidence {
            id: "evidence".to_string(),
            kind: "test".to_string(),
            reference: "test:factory-preflight".to_string(),
            summary: "passed".to_string(),
        }],
    }
}

#[test]
fn doctor_preflight_snapshot_includes_fable_taste_route() {
    let _env =
        crate::test_env_guard::TestEnvGuard::with_optional_vars(&[("CLAUDE_CONFIG_DIR", None)]);
    // Missing binaries produce deterministic unavailable evidence without auth/network probes.
    let snapshot = collect_capability_snapshot(
        &HashMap::new(),
        &[],
        Deadline::after(Duration::from_secs(1)),
    );
    let (identity, evidence) = snapshot
        .availability
        .iter()
        .find(|(identity, _)| identity.model == "claude-fable-5-2")
        .expect("doctor/preflight must collect the registry's taste recipe");
    assert_eq!(identity.harness, "claude");
    assert_eq!(identity.provider, "anthropic");
    assert_eq!(
        evidence.availability,
        cas_factory::CapabilityAvailability::Unavailable
    );
    assert!(cas_factory::resolve_lane("taste", &snapshot).is_err());
}

#[cfg(unix)]
#[test]
fn standard_lane_uses_registered_codex_accounts_cas_09fe() {
    use std::os::unix::fs::PermissionsExt;

    if let Some(home) = std::env::var_os("CAS_09FE_CAPABILITY_CHILD") {
        let home = PathBuf::from(home);
        let account = home.join(".codex-z-requester@example.test");
        let snapshot = collect_live_capability_snapshot();
        let decision = cas_factory::resolve_lane("standard", &snapshot)
            .expect("a logged-out default must not hide a usable registered Codex account");
        assert_eq!(decision.spec.cli, cas_mux::SupervisorCli::Codex);
        assert_eq!(decision.spec.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(decision.spec.effort, Some(cas_mux::Effort::XHigh));
        assert!(
            decision.spec.config_dir.is_none()
                || decision.spec.config_dir.as_deref() == account.to_str(),
            "lane routing must preserve the requester's account, even when another usable account sorts first: {:?}",
            decision.spec.config_dir
        );
        assert!(decision.warnings.is_empty());

        if std::env::var_os("CODEX_HOME").is_none() {
            assert!(
                decision.spec.config_dir.is_none(),
                "the shared recommender chooses the unscoped account"
            );
            for name in [
                ".codex-z-requester@example.test",
                ".codex-usable@example.test",
            ] {
                std::fs::remove_file(home.join(name).join("auth.json")).unwrap();
            }
            assert!(
                cas_factory::resolve_lane("standard", &collect_live_capability_snapshot())
                    .is_err(),
                "registered directories without usable logins cannot activate a lane"
            );
        }
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.remove("CODEX_HOME");
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    std::fs::write(
        &codex,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then echo 'codex 1.0'; exit 0; fi\nif [ -f \"${CODEX_HOME:-$HOME/.codex}/auth.json\" ]; then echo 'Logged in using ChatGPT'; else echo 'Not logged in'; exit 1; fi\n",
    ).unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let default = env.home().join(".codex");
    std::fs::create_dir_all(&default).unwrap();
    std::fs::write(default.join("config.toml"), "").unwrap();
    let account = env.home().join(".codex-usable@example.test");
    std::fs::create_dir_all(&account).unwrap();
    std::fs::write(account.join("auth.json"), "{}").unwrap();
    let requester = env.home().join(".codex-z-requester@example.test");
    std::fs::create_dir_all(&requester).unwrap();
    std::fs::write(requester.join("auth.json"), "{}").unwrap();

    // Keep the fake CLI on this child's PATH, never the process-global PATH.
    for selected in [Some(&requester), None] {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args([
            "--exact",
            "factory_preflight::tests::standard_lane_uses_registered_codex_accounts_cas_09fe",
            "--nocapture",
        ])
        .env("CAS_09FE_CAPABILITY_CHILD", env.home())
        .env("PATH", &bin);
        if let Some(selected) = selected {
            command.env("CODEX_HOME", selected);
        } else {
            command.env_remove("CODEX_HOME");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn disk_pressure_threshold_and_last_sweep_cas_d740() {
    let last = crate::artifacts::retention::host::SweepReport { at: 1_000, applied: true, used_percent: 70, ..Default::default() };
    for (percent, idle, now, due) in [(80, false, 1_001, false), (81, false, 1_001, true), (70, true, 1_001, false), (70, true, 1_300, true)] {
        assert_eq!(crate::artifacts::retention::host::automatic_due(Some(&last), percent, idle, now), due);
    }
    for (percent, warning) in [(79, false), (80, false), (81, true), (84, true)] {
        let mut facts = healthy_facts();
        facts.disk_percent = Some(percent);
        facts.last_sweep = Some(crate::artifacts::retention::host::SweepReport {
            at: 1_000, applied: true, incomplete: true, ..Default::default()
        });
        let report = build_report(facts);
        let finding = report.findings.iter().find(|finding| finding.code == "disk.pressure");
        assert_eq!(finding.is_some(), warning);
        if let Some(finding) = finding {
            assert_eq!(finding.severity, PreflightSeverity::Warning);
            assert!(finding.last_evidence_at.is_some());
        }
    }
}

fn healthy_facts() -> PreflightFacts {
    let receipts = vec![
        receipt(Harness::ClaudeCode, "2.1.0"),
        receipt(Harness::CodexCli, "0.146.0"),
        receipt(Harness::GrokBuild, "1.0.40"),
    ];
    let default_versions = receipts
        .iter()
        .map(|receipt| {
            (
                receipt.harness,
                VersionProbe::Observed(receipt.harness_version.clone()),
            )
        })
        .collect();
    PreflightFacts {
        binary: BinaryFacts {
            running_sha: "abcdef0".to_string(),
            source_sha: Some("abcdef0123456789".to_string()),
            configured_sha: None,
            configured_sha_invalid: false,
            source_probe_timed_out: false,
            provenance: DeploymentProvenance::default(),
            build_date: "2026-07-30".to_string(),
        },
        repository: Ok(RepositoryFacts {
            selector: "project:example".to_string(),
            target_branch: "main".to_string(),
        }),
        mcp: McpFacts {
            cas_initialized: true,
            configured: true,
            observed: false,
            tools: vec!["coordination".to_string(), "task".to_string()],
        },
        proxy: ProxyFacts {
            configured: 0,
            invalid_config: false,
            snapshot: Some(ProxySnapshotInput {
                generated_at_ms: 42,
                healthy: 0,
                degraded: 0,
                servers: Vec::new(),
            }),
            evidence_failure: None,
        },
        receipts,
        default_versions,
        required_harnesses: [Harness::ClaudeCode, Harness::CodexCli, Harness::GrokBuild]
            .into_iter()
            .collect(),
        capability_snapshot: {
            let mut snapshot = cas_factory::CapabilitySnapshot::default();
            for harness in registered_harnesses() {
                let model =
                    cas_factory::default_worker_model_for_cli(supervisor_harness(harness));
                let account_profile =
                    account_dir_for_harness(harness).unwrap_or_else(|| "default".into());
                let identity =
                    crate::capability::harness_route_identity(harness, model, &account_profile);
                snapshot.record(
                    identity,
                    cas_factory::CapabilityEvidence::new(
                        cas_factory::CapabilityAvailability::Available,
                        cas_factory::CapabilitySnapshot::now_ms(),
                    ),
                );
            }
            snapshot
        },
        disk_percent: Some(40),
        last_sweep: None,
        cloud_queue: CloudQueueFacts {
            held_personal: 0,
            team_only: false,
            health: None,
            pending_warning: 200,
            oldest_warning_secs: 6 * 60 * 60,
        },
        runtime_elapsed_ms: 12,
    }
}

#[test]
fn healthy_report_is_ready_and_unblocked() {
    let report = build_report(healthy_facts());
    assert_eq!(report.schema_version, 2);
    assert_eq!(report.overall, PreflightOverall::Ready);
    assert!(!report.factory_blocked);
    assert!(report.findings.is_empty());
    assert!(report
        .harnesses
        .iter()
        .all(|harness| harness.capability == cas_factory::CapabilityAvailability::Available));
}

#[test]
fn cas_db92_team_linked_personal_backlog_names_team_only_and_backfill() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    crate::cloud::set_canonical_id_in_config_toml(&root, "p").unwrap();
    let mut cloud = crate::cloud::CloudConfig::default();
    cloud.set_team("550e8400-e29b-41d4-a716-446655440000", "test");
    cloud.save_to_cas_dir(&root).unwrap();
    let queue = SyncQueue::open(&root).unwrap();
    queue.init().unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    for (id, private) in [("held", false), ("private", true)] {
        let mut task = crate::types::Task::new(id.into(), id.into());
        task.origin_project = Some("p".into());
        if private {
            task.share = Some(crate::types::ShareScope::Private);
        }
        tasks.add(&task).unwrap();
        queue.enqueue(
            crate::cloud::EntityType::Task,
            id,
            crate::cloud::SyncOperation::Upsert,
            Some(&serde_json::to_string(&task).unwrap()),
        ).unwrap();
    }
    queue.enqueue(crate::cloud::EntityType::Task, "deleted", crate::cloud::SyncOperation::Delete, None).unwrap();
    let mut findings = Vec::new();
    classify_cloud_queue(collect_cloud_queue_facts(&root), &mut findings);
    let finding = findings.iter().find(|f| f.code == "cloud.personal_queue_held").expect("small held backlog must warn before age/size thresholds");

    assert!(finding.remediation.contains("cas config set cloud.team_only true"));
    assert!(finding.remediation.contains("cas cloud queue migrate-to-team"));

    queue.migrate_personal_to_team("550e8400-e29b-41d4-a716-446655440000", "p", true).unwrap();
    let mut after_migration = Vec::new();
    classify_cloud_queue(collect_cloud_queue_facts(&root), &mut after_migration);
    assert!(!after_migration.iter().any(|f| f.code == "cloud.personal_queue_held"));
}

#[test]
fn unhealthy_cloud_queue_warns_but_never_blocks_factory() {
    let mut facts = healthy_facts();
    facts.cloud_queue.health = Some(QueueHealth {
        pending: 201,
        oldest_item: Some(chrono::Utc::now() - chrono::Duration::hours(7)),
        oldest_age_secs: Some(7 * 60 * 60),
        last_error: Some("Network error: offline".to_string()),
        unreviewed_conflicts: 3,
    });

    let report = build_report(facts);
    let finding = report
        .findings
        .iter()
        .find(|finding| finding.code == "cloud.queue_unhealthy")
        .expect("cloud queue health warning");
    assert_eq!(finding.severity, PreflightSeverity::Warning);

    assert!(finding.message.contains("Network error: offline"));

    assert!(!report.factory_blocked);
}

#[test]
fn healthy_cloud_queue_stays_silent() {
    let mut facts = healthy_facts();
    facts.cloud_queue.health = Some(QueueHealth {
        pending: 2,
        oldest_item: Some(chrono::Utc::now()),
        oldest_age_secs: Some(5),
        last_error: None,
        unreviewed_conflicts: 0,
    });

    let report = build_report(facts);
    assert!(
        report
            .findings
            .iter()
            .all(|finding| finding.code != "cloud.queue_unhealthy")
    );
}

#[test]
fn stale_or_dirty_binary_warns_without_blocking() {
    let mut facts = healthy_facts();
    facts.binary.running_sha = "abcdef0-dirty".to_string();
    let report = build_report(facts);
    assert_eq!(report.binary.state, ComponentState::Stale);
    assert_eq!(report.overall, PreflightOverall::Warn);
    assert!(!report.factory_blocked);
}

#[test]
fn cas_b0c5_classifies_history_without_overriding_explicit_or_untrusted_identity() {
    for (relation, released, state, code) in [
        (
            DeploymentRelation::Ahead,
            false,
            ComponentState::Ready,
            "binary.checkout_behind",
        ),
        (
            DeploymentRelation::Behind,
            true,
            ComponentState::Stale,
            "binary.deployment_stale",
        ),
        (
            DeploymentRelation::DivergedDocumentation,
            true,
            ComponentState::Ready,
            "binary.checkout_diverged",
        ),
        (
            DeploymentRelation::DivergedDocumentation,
            false,
            ComponentState::Stale,
            "binary.deployment_diverged",
        ),
        (
            DeploymentRelation::DivergedRuntime,
            true,
            ComponentState::Stale,
            "binary.deployment_diverged",
        ),
        (
            DeploymentRelation::Unavailable,
            true,
            ComponentState::Stale,
            "binary.deployment_unverified",
        ),
        (
            DeploymentRelation::TimedOut,
            true,
            ComponentState::Stale,
            "binary.deployment_unverified",
        ),
    ] {
        let mut facts = healthy_facts();
        facts.binary.source_sha = Some("1234567".to_string());
        facts.binary.provenance = DeploymentProvenance { relation, released };
        let report = build_report(facts.clone());
        assert_eq!(report.binary.state, state);
        assert!(report.findings.iter().any(|finding| finding.code == code));
        assert!(!report.factory_blocked);
        if state == ComponentState::Ready {
        }

        facts.binary.configured_sha = Some("7654321".to_string());
        let pinned = build_report(facts.clone());
        assert_eq!(pinned.binary.state, ComponentState::Stale);
        assert!(
            pinned
                .findings
                .iter()
                .any(|finding| finding.code == "binary.deployment_stale")
        );
        facts.binary.configured_sha = Some(facts.binary.running_sha.clone());
        assert_eq!(
            build_report(facts.clone()).binary.state,
            ComponentState::Ready
        );

        facts.binary.configured_sha = None;
        for untrusted in ["unknown", "abcdef0-dirty"] {
            facts.binary.running_sha = untrusted.to_string();
            let report = build_report(facts.clone());
            assert_eq!(report.binary.state, ComponentState::Stale);
            assert!(
                report
                    .findings
                    .iter()
                    .any(|finding| finding.code == "binary.identity_untrusted")
            );
        }
    }
}

#[test]
fn cas_b0c5_tagged_runtime_vs_docs_and_required_code_uses_real_git_evidence() {
    let fixture_version = "9.99.7";
    let fixture_tag = format!("v{fixture_version}");
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args([
                "-c",
                "user.name=Preflight Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(repo.path().join("cas-cli/src")).unwrap();
    std::fs::write(repo.path().join("cas-cli/src/runtime.rs"), "base").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(
        repo.path().join("cas-cli/src/runtime.rs"),
        "released change",
    )
    .unwrap();
    git(&["commit", "-qam", "release"]);
    let running = git(&["rev-parse", "HEAD"]);
    git(&["tag", "-a", &fixture_tag, "-m", "release"]);
    git(&["checkout", "-qb", "docs", &base]);
    std::fs::create_dir(repo.path().join(".claude")).unwrap();
    std::fs::write(repo.path().join(".claude/CODEMAP.md"), "updated map").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "documentation"]);
    let source = git(&["rev-parse", "HEAD"]);
    let docs_source = source.clone();
    let deadline = Deadline::after(Duration::from_secs(3));
    let probe = crate::mcp::tools::core::task::repo_context::BoundedRepoProbe::new(
        deadline,
        GIT_PROBE_TIMEOUT,
        8,
    );
    let provenance = probe_deployment_provenance(
        repo.path(),
        &source,
        &running[..7],
        fixture_version,
        &probe,
        deadline,
    );
    assert_eq!(
        provenance.relation,
        DeploymentRelation::DivergedDocumentation
    );
    assert!(
        provenance.released,
        "annotated release tag must resolve to the runtime commit"
    );
    let mut facts = healthy_facts();
    facts.binary.running_sha = running.clone();
    facts.binary.source_sha = Some(source.clone());
    facts.binary.provenance = provenance;
    let report = build_report(facts);
    assert_eq!(report.binary.state, ComponentState::Ready);
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.code == "binary.checkout_diverged")
    );
    assert_eq!(
        probe_deployment_provenance(
            repo.path(),
            &base,
            &running,
            fixture_version,
            &probe,
            deadline
        )
        .relation,
        DeploymentRelation::Ahead
    );
    assert_eq!(
        probe_deployment_provenance(
            repo.path(),
            &running,
            &base,
            fixture_version,
            &probe,
            deadline
        )
        .relation,
        DeploymentRelation::Behind
    );

    git(&["tag", "-d", &fixture_tag]);
    assert!(
        !probe_deployment_provenance(
            repo.path(),
            &source,
            &running,
            fixture_version,
            &probe,
            deadline
        )
        .released
    );
    git(&["tag", &fixture_tag, &base]);
    assert!(
        !probe_deployment_provenance(
            repo.path(),
            &source,
            &running,
            fixture_version,
            &probe,
            deadline
        )
        .released
    );
    git(&["tag", "-d", &fixture_tag]);
    git(&["tag", &fixture_tag, &running]);
    // Builtin guidance is embedded runtime input, not ordinary docs.
    std::fs::write(
        repo.path().join("cas-cli/src/skill.md"),
        "required guidance",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "required runtime input"]);
    let source = git(&["rev-parse", "HEAD"]);
    let provenance = probe_deployment_provenance(
        repo.path(),
        &source,
        &running,
        fixture_version,
        &probe,
        deadline,
    );
    assert_eq!(provenance.relation, DeploymentRelation::DivergedRuntime);
    assert!(provenance.released);
    let mut facts = healthy_facts();
    facts.binary.source_sha = Some(source);
    facts.binary.running_sha = running.clone();
    facts.binary.provenance = provenance;
    assert_eq!(build_report(facts).binary.state, ComponentState::Stale);

    git(&["checkout", "-q", "--detach", &docs_source]);
    std::fs::create_dir_all(repo.path().join("docs/review")).unwrap();
    std::fs::write(
        repo.path().join("docs/review/pr-body.md"),
        "embedded template",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "required embedded template"]);
    let source = git(&["rev-parse", "HEAD"]);
    assert_eq!(
        probe_deployment_provenance(
            repo.path(),
            &source,
            &running,
            fixture_version,
            &probe,
            deadline
        )
        .relation,
        DeploymentRelation::DivergedRuntime,
        "documentation embedded by production code must not be exempted"
    );
}

#[test]
fn cas_b0c5_provenance_deadline_preserves_unverified_warning() {
    let repo = tempfile::tempdir().unwrap();
    let deadline = Deadline::after(Duration::ZERO);
    let probe = crate::mcp::tools::core::task::repo_context::BoundedRepoProbe::new(
        deadline,
        GIT_PROBE_TIMEOUT,
        8,
    );
    let provenance = probe_deployment_provenance(
        repo.path(),
        "1234567",
        "abcdef0",
        cas_types::CAS_VERSION,
        &probe,
        deadline,
    );
    assert_eq!(provenance.relation, DeploymentRelation::TimedOut);
    let mut facts = healthy_facts();
    facts.binary.source_sha = Some("1234567".to_string());
    facts.binary.provenance = provenance;
    let report = build_report(facts);
    assert_eq!(report.binary.state, ComponentState::Stale);
    assert!(
        report
            .timed_out_components
            .iter()
            .any(|component| component == "binary.provenance")
    );
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.code == "binary.deployment_unverified")
    );
}

#[test]
fn short_and_full_shas_match_symmetrically() {
    let full = "abcdef0123456789abcdef0123456789abcdef01";
    assert!(shas_compatible(full, "abcdef0"));
    assert!(shas_compatible("abcdef0", full));
    assert!(shas_compatible("abcdef01", "abcdef0"));
    assert!(!shas_compatible(full, "1234567"));
    assert!(!shas_compatible("abcdef", full));
}

#[test]
fn wrong_or_ambiguous_repository_is_critical() {
    for failure in [RepositoryFailure::Wrong, RepositoryFailure::Ambiguous] {
        let mut facts = healthy_facts();
        facts.repository = Err(failure);
        let report = build_report(facts);
        assert_eq!(report.repository.state, ComponentState::Critical);
        assert!(report.factory_blocked);
    }
}

#[test]
fn candidate_limit_names_the_supported_registry_only_recovery() {
    let mut facts = healthy_facts();
    facts.repository = Err(RepositoryFailure::CandidateLimit);
    let report = build_report(facts);
    let finding = report
        .findings
        .iter()
        .find(|finding| finding.code == "repository.candidate_limit")
        .expect("candidate-limit finding");

    assert!(report.factory_blocked);
    assert!(
        finding
            .remediation
            .contains("cas known-repos prune-missing --dry-run")
    );
    assert!(
        finding
            .remediation
            .contains("cas known-repos prune-missing")
    );
}

#[test]
fn missing_registration_is_critical_for_cli_but_live_mcp_observation_is_sufficient() {
    let mut cli = healthy_facts();
    cli.mcp.configured = false;
    let cli_report = build_report(cli);
    assert!(cli_report.factory_blocked);

    let mut mcp = healthy_facts();
    mcp.mcp.configured = false;
    mcp.mcp.observed = true;
    let mcp_report = build_report(mcp);
    assert_eq!(mcp_report.cas_mcp.state, ComponentState::Ready);
    assert!(!mcp_report.factory_blocked);
}

#[test]
fn missing_required_cas_tool_is_critical_even_when_observed() {
    let mut facts = healthy_facts();
    facts.mcp.observed = true;
    facts.mcp.tools = vec!["system".to_string()];
    let report = build_report(facts);
    assert!(report.factory_blocked);
    assert_eq!(
        report.cas_mcp.missing_required_tools,
        vec!["coordination", "task"]
    );
}

#[test]
fn optional_degradation_is_redacted_warning_and_never_blocks() {
    let mut facts = healthy_facts();
    facts.proxy = ProxyFacts {
        configured: 1,
        invalid_config: false,
        evidence_failure: None,
        snapshot: Some(ProxySnapshotInput {
            generated_at_ms: 42,
            healthy: 0,
            degraded: 1,
            servers: vec![OptionalUpstreamPreflight {
                name: "optional".to_string(),
                transport: "http".to_string(),
                state: "backoff".to_string(),
                executable: None,
                attempts: 2,
                consecutive_failures: 2,
                tool_count: 0,
                last_error_code: Some("authentication_required".to_string()),
                last_error: None,
                last_attempt_at_ms: Some(40),
                next_retry_at_ms: Some(50),
            }],
        }),
    };
    let report = build_report(facts);
    assert_eq!(report.optional_upstreams.state, ComponentState::Degraded);
    assert!(!report.factory_blocked);
    let json = serde_json::to_string(&report).unwrap();
    for forbidden in ["https://", "Bearer ", "token=", "/home/"] {
        assert!(!json.contains(forbidden), "{forbidden} leaked: {json}");
    }
}

#[cfg(feature = "mcp-proxy")]
#[test]
fn forged_cached_proxy_health_is_sanitized_before_preflight_json() {
    // cas-c220 (GH #89): the snapshot below is only readable while its
    // `config_fingerprint` still matches the merged USER + project proxy
    // config, and the user half resolves through XDG_CONFIG_HOME/HOME at
    // call time. Pin both for the whole body (fixture write through
    // `collect_proxy_facts`) so a concurrent test repointing HOME cannot
    // invalidate the fingerprint and empty out `optional_upstreams`.
    let config_root = tempfile::tempdir().unwrap();
    let config_home = config_root.path().join(".config");
    std::fs::create_dir_all(&config_home).unwrap();
    let _env = crate::test_env_guard::TestEnvGuard::with_optional_vars(&[
        ("HOME", Some(config_root.path().to_str().unwrap())),
        ("XDG_CONFIG_HOME", Some(config_home.to_str().unwrap())),
    ]);
    let temp = tempfile::tempdir().unwrap();
    let first_name = "https://user:token@example.invalid/private";
    let second_name = "/home/operator/.config/secret-token";
    let forged = cmcp_core::ProxyHealthSnapshot {
        session_id: "forged-cache".to_string(),
        generated_at_ms: 42,
        healthy: 0,
        degraded: 2,
        servers: vec![
            cmcp_core::UpstreamHealth {
                name: first_name.to_string(),
                transport: "Bearer cache-secret".to_string(),
                state: cmcp_core::UpstreamState::Backoff,
                executable: None,
                attempts: 1,
                consecutive_failures: 1,
                tool_count: 0,
                last_error_code: Some("token=cache-secret\ncontrol".to_string()),
                last_error: Some("token=cache-secret\ncontrol".to_string()),
                last_attempt_at_ms: Some(40),
                next_retry_at_ms: Some(50),
                connected: false,
                last_success_at_ms: None,
                last_failure_code: None,
                last_failure_at_ms: None,
            },
            cmcp_core::UpstreamHealth {
                name: second_name.to_string(),
                transport: "http".to_string(),
                state: cmcp_core::UpstreamState::Backoff,
                executable: None,
                attempts: 1,
                consecutive_failures: 1,
                tool_count: 0,
                last_error_code: Some("timeout".to_string()),
                last_error: None,
                last_attempt_at_ms: Some(40),
                next_retry_at_ms: Some(50),
                connected: false,
                last_success_at_ms: None,
                last_failure_code: None,
                last_failure_at_ms: None,
            },
        ],
    };
    let mut config = cmcp_core::config::Config::default();
    for name in [first_name, second_name] {
        config.add_server(
            name.to_string(),
            cmcp_core::config::ServerConfig::Http {
                url: "https://example.invalid/mcp".to_string(),
                auth: None,
                headers: std::collections::HashMap::new(),
                oauth: false,
            },
        );
    }
    config.save_to(&temp.path().join("proxy.toml")).unwrap();
    let merged =
        cmcp_core::config::Config::load_merged(Some(temp.path().join("proxy.toml").as_path()))
            .unwrap();
    let generated_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let snapshot = crate::mcp::ProxySnapshotCache {
        schema_version: 1,
        generation: "snapshot-forged-1".to_string(),
        generated_at_ms,
        config_fingerprint: Some(crate::mcp::proxy_config_fingerprint(&merged)),
        state: crate::mcp::ProxySnapshotState::Ready,
        failure: None,
        catalog: std::collections::BTreeMap::new(),
        health: cmcp_core::ProxyHealthSnapshot {
            generated_at_ms,
            ..forged
        },
    };
    std::fs::write(
        temp.path().join("proxy_snapshot.json"),
        serde_json::to_vec(&snapshot).unwrap(),
    )
    .unwrap();

    let mut facts = healthy_facts();
    facts.proxy = collect_proxy_facts(temp.path(), None);
    let report = build_report(facts);
    let servers = &report.optional_upstreams.servers;
    assert_eq!(servers.len(), 2);
    assert_ne!(servers[0].name, servers[1].name);
    for server in servers {
        assert!(server.name.starts_with("upstream-"));
        assert_eq!(server.name.len(), "upstream-".len() + 32);
    }
    assert_eq!(servers[0].transport, "unknown");
    assert_eq!(servers[0].last_error_code.as_deref(), Some("unknown"));
    assert_eq!(
        servers[0].last_error.as_deref(),
        Some("token=[redacted] control")
    );
    assert_eq!(servers[1].transport, "http");
    assert_eq!(servers[1].last_error_code.as_deref(), Some("timeout"));

    let json = serde_json::to_string(&report).unwrap();
    for forbidden in [
        first_name,
        second_name,
        "Bearer cache-secret",
        "token=cache-secret",
    ] {
        assert!(!json.contains(forbidden), "{forbidden:?} leaked: {json}");
    }
}

#[test]
fn validated_default_version_drift_is_stale_warning_not_blocker() {
    let mut facts = healthy_facts();
    facts.default_versions.insert(
        Harness::GrokBuild,
        VersionProbe::Observed("1.0.41".to_string()),
    );
    let report = build_report(facts);
    let grok = report
        .harnesses
        .iter()
        .find(|harness| harness.harness == "grok")
        .unwrap();
    assert_eq!(grok.validated_version.as_deref(), Some("1.0.40"));
    assert_eq!(grok.default_version.as_deref(), Some("1.0.41"));
    assert_eq!(grok.state, ComponentState::Stale);
    assert!(!report.factory_blocked);
}

#[test]
fn embedded_claude_21337_receipt_makes_matching_default_ready() {
    let mut facts = healthy_facts();
    facts.receipts = harness_conformance_receipts().unwrap();
    facts.default_versions.insert(
        Harness::ClaudeCode,
        VersionProbe::Observed("2.1.337".to_string()),
    );
    facts.required_harnesses = [Harness::ClaudeCode].into_iter().collect();
    let report = build_report(facts);
    let claude = report
        .harnesses
        .iter()
        .find(|harness| harness.harness == "claude")
        .unwrap();
    assert_eq!(claude.state, ComponentState::Ready);
    assert_eq!(claude.validated_version.as_deref(), Some("2.1.337"));
    assert_eq!(
        claude.receipt_id.as_deref(),
        Some("claude-code-2.1.337-2026-12-07")
    );
}

fn report_for_claude_version(version: &str) -> FactoryPreflightReport {
    let mut facts = healthy_facts();
    facts.receipts = harness_conformance_receipts().unwrap();
    facts.default_versions.insert(
        Harness::ClaudeCode,
        VersionProbe::Observed(version.to_string()),
    );
    facts.required_harnesses = [Harness::ClaudeCode].into_iter().collect();
    build_report(facts)
}

#[test]
fn claude_version_floor_warns_below_without_blocking_and_names_upgrade() {
    let report = report_for_claude_version("2.1.336");
    let claude = report
        .harnesses
        .iter()
        .find(|row| row.harness == "claude")
        .unwrap();
    assert_eq!(claude.state, ComponentState::Stale);
    assert_eq!(claude.default_version.as_deref(), Some("2.1.336"));
    assert_eq!(claude.validated_version.as_deref(), Some("2.1.337"));
    assert_eq!(report.overall, PreflightOverall::Warn);
    assert!(!report.factory_blocked);
    let finding = report
        .findings
        .iter()
        .find(|finding| finding.code == "harness.claude_below_validated")
        .unwrap();
    assert_eq!(finding.severity, PreflightSeverity::Warning);
    assert!(finding.message.contains("2.1.336"));
    assert!(finding.message.contains("2.1.337"));

    let human = render_factory_preflight_human(&report);
    assert!(human.contains("2.1.336"));
    assert!(human.contains("2.1.337"));
    assert!(human.contains("`claude update`"));
}

#[test]
fn claude_version_floor_accepts_pin_and_keeps_newer_version_as_drift() {
    let at = report_for_claude_version("2.1.337");
    let at_claude = at
        .harnesses
        .iter()
        .find(|row| row.harness == "claude")
        .unwrap();
    assert_eq!(at_claude.state, ComponentState::Ready);
    assert!(
        !at.findings
            .iter()
            .any(|finding| finding.code == "harness.claude_below_validated")
    );

    let above = report_for_claude_version("2.1.338");
    let above_claude = above
        .harnesses
        .iter()
        .find(|row| row.harness == "claude")
        .unwrap();
    assert_eq!(above_claude.state, ComponentState::Stale);
    assert!(!above.factory_blocked);
    assert!(
        above
            .findings
            .iter()
            .any(|finding| finding.code == "harness.version_drift")
    );
    assert!(
        !above
            .findings
            .iter()
            .any(|finding| finding.code == "harness.claude_below_validated")
    );
}

#[test]
fn receipt_time_observation_never_substitutes_for_live_default() {
    let mut facts = healthy_facts();
    facts
        .default_versions
        .insert(Harness::CodexCli, VersionProbe::Unavailable);
    let report = build_report(facts);
    let codex = report
        .harnesses
        .iter()
        .find(|harness| harness.harness == "codex")
        .unwrap();
    assert_eq!(codex.default_version, None);
    assert_eq!(codex.default_probe, ProbeState::Unavailable);
    assert_eq!(
        codex.receipt_observed_default_version.as_deref(),
        Some("0.146.0")
    );
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.code == "harness.default_unavailable")
    );
}

#[test]
fn configured_role_policy_makes_optional_unvalidated_harnesses_informational() {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join(".cas")).unwrap();
    std::fs::write(
        project.path().join(".cas/config.toml"),
        "[llm.supervisor]\nharness = \"codex\"\n[llm.worker]\nharness = \"codex\"\n",
    )
    .unwrap();
    let required = required_harnesses(project.path());
    assert_eq!(required, [Harness::CodexCli].into_iter().collect());

    let mut facts = healthy_facts();
    facts.required_harnesses = required;
    facts
        .receipts
        .retain(|receipt| receipt.harness == Harness::CodexCli);
    facts
        .default_versions
        .retain(|harness, _| *harness == Harness::CodexCli);
    let report = build_report(facts);
    assert_eq!(report.overall, PreflightOverall::Ready);
    assert!(report.findings.is_empty());
    assert!(
        report
            .harnesses
            .iter()
            .find(|harness| harness.harness == "claude")
            .is_some_and(
                |harness| !harness.required && harness.state == ComponentState::Missing
            )
    );
}

#[test]
fn default_role_policy_requires_real_supervisor_and_worker_harnesses() {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join(".cas")).unwrap();
    std::fs::write(project.path().join(".cas/config.toml"), "").unwrap();
    assert_eq!(
        required_harnesses(project.path()),
        [Harness::ClaudeCode, Harness::CodexCli]
            .into_iter()
            .collect()
    );
}

#[test]
fn opencode_role_policy_requires_its_typed_receipt_and_version_probe() {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join(".cas")).unwrap();
    std::fs::write(
        project.path().join(".cas/config.toml"),
        "[llm.supervisor]\nharness = \"opencode\"\n[llm.worker]\nharness = \"opencode\"\n",
    )
    .unwrap();
    assert_eq!(
        required_harnesses(project.path()),
        [Harness::OpenCode].into_iter().collect()
    );

    let mut facts = healthy_facts();
    facts.required_harnesses = [Harness::OpenCode].into_iter().collect();
    facts.default_versions.insert(
        Harness::OpenCode,
        VersionProbe::Observed("1.18.23".to_string()),
    );
    let report = build_report(facts);
    let opencode = report
        .harnesses
        .iter()
        .find(|harness| harness.harness == "opencode")
        .unwrap();
    assert!(opencode.required);
    assert_eq!(opencode.default_version.as_deref(), Some("1.18.23"));
    assert_eq!(opencode.state, ComponentState::Missing);
    assert!(report.findings.iter().any(|finding| {
        finding.code == "harness.receipt_missing" && finding.component == "harness.opencode"
    }));
}

#[test]
fn typed_deadline_evidence_has_no_path_or_command_content() {
    let mut facts = healthy_facts();
    facts.repository = Err(RepositoryFailure::TimedOut);
    facts
        .default_versions
        .insert(Harness::CodexCli, VersionProbe::TimedOut);
    let report = build_report(facts);
    assert_eq!(
        report.timed_out_components,
        vec!["harness.codex", "repository"]
    );
    let json = serde_json::to_string(&report).unwrap();
    assert!(json.contains("repository.probe_timed_out"));
    for forbidden in ["git -C", "/home/", "CAS_SOURCE_DIR="] {
        assert!(!json.contains(forbidden), "{forbidden} leaked: {json}");
    }
}

#[test]
fn downstream_project_head_is_not_used_as_cas_source_sha() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("Cargo.toml"), "[package]\nname='app'\n").unwrap();
    let probe = crate::mcp::tools::core::task::repo_context::BoundedRepoProbe::new(
        Deadline::after(Duration::from_secs(1)),
        Duration::from_millis(200),
        8,
    );
    let facts =
        collect_binary_facts(temp.path(), &probe, Deadline::after(Duration::from_secs(1)));
    assert_eq!(facts.source_sha, None);
}

#[test]
fn repository_collection_keeps_host_home_separate_from_project_cas_root() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(project.path())
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "-q", "-b", "main"]);
    git(&[
        "remote",
        "add",
        "origin",
        "fixture@example.invalid:/org/preflight-boundary.git",
    ]);
    std::fs::create_dir(project.path().join(".cas")).unwrap();

    let active = crate::mcp::tools::core::task::repo_context::resolve_path_context(
        project.path(),
        "main",
    )
    .unwrap();
    let configured = crate::mcp::tools::core::task::repo_context::resolve_path_context(
        project.path(),
        "main",
    )
    .unwrap();
    assert_eq!(active.repo_selector, "remote:example.invalid/org/preflight-boundary");
    assert_eq!(active.repo_selector, configured.repo_selector);
    let resolved = crate::mcp::tools::core::task::repo_context::resolve_repo_context(
        &project.path().join(".cas"),
        &cas_types::WorkTarget {
            repo_selector: active.repo_selector.clone(),
            target_branch: "main".to_string(),
        },
    );
    assert!(resolved.is_ok(), "direct resolution failed: {resolved:?}");

    let probe = crate::mcp::tools::core::task::repo_context::BoundedRepoProbe::new(
        Deadline::after(Duration::from_secs(2)),
        Duration::from_millis(500),
        8,
    );
    let facts = collect_repository_facts(project.path(), &project.path().join(".cas"), &probe);
    assert!(
        matches!(facts, Ok(RepositoryFacts { ref selector, ref target_branch })
            if selector == "remote:example.invalid/org/preflight-boundary" && target_branch == "main"),
        "unexpected repository facts: {facts:?}"
    );
}

#[test]
fn repository_preflight_honors_binding_without_disclosing_host_paths() {
    use cas_store::KnownRepoStore;

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    crate::store::known_repos::ensure_host_schema().unwrap();
    let home = dirs::home_dir().unwrap();
    let clone_a = home.join("clone-a");
    let clone_b = home.join("clone-b");
    let git = |repo: &Path, args: &[&str]| {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(repo)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .status()
                .unwrap()
                .success()
        );
    };
    for repo in [&clone_a, &clone_b] {
        std::fs::create_dir(repo).unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        git(
            repo,
            &[
                "remote",
                "add",
                "origin",
                "git@github.com:org/preflight-shared.git",
            ],
        );
        std::fs::create_dir(repo.join(".cas")).unwrap();
        crate::store::known_repos::register_repo_strict(repo).unwrap();
    }
    let (selector, root_b, common_b) =
        crate::mcp::tools::core::task::repo_context::binding_identity_for_path(&clone_b)
            .unwrap();
    crate::store::known_repos::open_host_known_repo_store()
        .unwrap()
        .bind(&selector, &root_b, &common_b)
        .unwrap();

    let probe = crate::mcp::tools::core::task::repo_context::BoundedRepoProbe::new(
        Deadline::after(Duration::from_secs(2)),
        Duration::from_millis(500),
        8,
    );
    let ready = collect_repository_facts(&clone_b, &clone_b.join(".cas"), &probe);
    assert!(matches!(ready, Ok(RepositoryFacts { ref selector, .. })
        if selector == "remote:github.com/org/preflight-shared"));
    assert!(matches!(
        collect_repository_facts(&clone_a, &clone_a.join(".cas"), &probe),
        Err(RepositoryFailure::Wrong)
    ));

    git(
        &clone_b,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:org/changed.git",
        ],
    );
    let stale = collect_repository_facts(&clone_a, &clone_a.join(".cas"), &probe);
    assert!(matches!(stale, Err(RepositoryFailure::StaleBinding)));
    let mut findings = Vec::new();
    let report = classify_repository(stale, &mut findings);
    let serialized = serde_json::to_string(&(report, findings)).unwrap();
    assert!(serialized.contains("repository.binding_stale"));
    assert!(!serialized.contains(home.to_string_lossy().as_ref()));
    assert!(!serialized.contains(clone_a.to_string_lossy().as_ref()));
    assert!(!serialized.contains(clone_b.to_string_lossy().as_ref()));
}

#[cfg(unix)]
#[test]
fn failed_version_probe_is_killed_within_bound() {
    let result = probe_command_version(
        "sh",
        &["-c", "sleep 10"],
        Deadline::after(Duration::from_millis(75)),
    );
    assert_eq!(result, VersionProbe::TimedOut);
}

#[test]
fn human_projection_is_concise_and_uses_same_findings() {
    let mut facts = healthy_facts();
    facts.binary.running_sha = "unknown".to_string();
    let report = build_report(facts);
    let human = render_factory_preflight_human(&report);

    assert!(human.contains("binary.identity_untrusted"));
    assert!(human.contains("capability=Available"));
    assert!(human.contains("grok: ") && human.contains("guard_tool_names (cas-f9be)"));
    assert!(!human.contains("/home/"));
}
