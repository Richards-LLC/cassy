//! Fixtures shared by these unit tests and the `cas` application's tests.

use super::*;

pub(super) fn receipt(harness: Harness, version: &str) -> HarnessConformanceReceipt {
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

pub(super) fn healthy_facts() -> PreflightFacts {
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
        gateway: GatewayReadiness::Off,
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
                    harness_route_identity(harness, model, &account_profile);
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

#[cfg(feature = "mcp-proxy")]
pub fn report_with_cached_proxy(cas_root: &Path) -> FactoryPreflightReport {
    let mut facts = healthy_facts();
    facts.proxy = collect_proxy_facts(cas_root, None, &Application);
    build_report(facts)
}

/// The capability snapshot when no harness binary is installed and no
/// receipt exists.
pub fn capability_snapshot_without_binaries(deadline: Deadline) -> cas_factory::CapabilitySnapshot {
    collect_capability_snapshot_with_gateway(
        &HashMap::new(),
        &[],
        deadline,
        &GatewayReadiness::Off,
    )
}
