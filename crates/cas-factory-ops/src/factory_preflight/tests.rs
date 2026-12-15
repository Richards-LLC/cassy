use super::test_support::{healthy_facts, receipt};
use super::*;

/// Bounded `git` under one shared deadline, as the application's repository
/// probe runs it.
struct GitProbe {
    deadline: Deadline,
    per_command_cap: Duration,
}

impl RepositoryProbe for GitProbe {
    fn git_output(&self, root: &Path, args: &[&str]) -> Result<String, BoundedCommandError> {
        let output = run_command(
            Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0"),
            self.deadline,
            self.per_command_cap,
        )?;
        let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if output.status.success() && !value.is_empty() {
            Ok(value)
        } else {
            Err(BoundedCommandError::Io)
        }
    }

    fn collect_repository_facts(
        &self,
        _project_root: &Path,
        _cas_root: &Path,
    ) -> Result<RepositoryFacts, RepositoryFailure> {
        unreachable!("these tests probe Git output only")
    }
}

fn git_probe(deadline: Deadline, per_command_cap: Duration) -> GitProbe {
    GitProbe {
        deadline,
        per_command_cap,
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
    let probe = git_probe(deadline, GIT_PROBE_TIMEOUT);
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
    let probe = git_probe(deadline, GIT_PROBE_TIMEOUT);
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
    let probe = git_probe(
        Deadline::after(Duration::from_secs(1)),
        Duration::from_millis(200),
    );
    let facts =
        collect_binary_facts(temp.path(), &probe, Deadline::after(Duration::from_secs(1)));
    assert_eq!(facts.source_sha, None);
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
