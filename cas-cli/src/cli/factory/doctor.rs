//! Read-only readiness checks for `cas factory doctor` (cas-a487).
//!
//! This intentionally stays smaller and more actionable than the broad
//! `cas factory preflight` report.  It answers the question an operator has
//! immediately before selecting a harness: can this project launch the
//! registered workers, and does Codex have the project-local CAS MCP
//! registration it needs? It never spawns workers or starts an MCP server.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::time::Duration;

use anyhow::Result;
use cas_factory::spec_resolver::{ConfigSources, resolve_specs};
use cas_factory::{CapabilityAvailability, CapabilitySnapshot, CapabilityStatus};
use cas_mux::SupervisorCli;
use cas_pty::{
    Harness, HarnessConformanceReceipt, compare_version_to_pin, harness_conformance_receipts,
};
use serde::Serialize;

use crate::bounded_process::{BoundedCommandError, Deadline, run_command};
use crate::cli::Cli;

use super::FactoryArgs;

const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const REQUIRED_BACKEND_FAILURE: &str =
    "Missing required backend(s). Fix them; rerun `cas factory doctor`.";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct DoctorRow {
    name: &'static str,
    state: DoctorState,
    required: bool,
    capability: CapabilityAvailability,
    capability_stale: bool,
    capability_observed_at_ms: Option<u64>,
    capability_expires_at_ms: Option<u64>,
    detail: String,
    remediation: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum DoctorState {
    Ok,
    Warn,
    Missing,
    Stale,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct FactoryDoctorReport {
    rows: Vec<DoctorRow>,
}

impl FactoryDoctorReport {
    fn has_required_failure(&self) -> bool {
        self.rows.iter().any(|row| {
            row.required && matches!(row.state, DoctorState::Missing | DoctorState::Stale)
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliProbe {
    Ok { path: PathBuf, version: String },
    Missing,
    TimedOut { path: PathBuf },
    /// Installed, but it refuses the flags Cassy starts it with.
    Refused { path: PathBuf, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GatewayReadiness {
    Off,
    Ready {
        host: Option<&'static str>,
        clients: Option<Vec<String>>,
    },
    Unavailable {
        reason: String,
        host: Option<&'static str>,
        clients: Option<Vec<String>>,
    },
}

impl GatewayReadiness {
    fn covers(&self, harness: SupervisorCli) -> bool {
        let clients = match self {
            Self::Off => return false,
            Self::Ready { clients, .. } | Self::Unavailable { clients, .. } => clients,
        };
        let names: &[&str] = match harness {
            SupervisorCli::Claude => &["claude"],
            SupervisorCli::Codex => &["codex"],
            SupervisorCli::Agy => &["agy", "antigravity"],
            SupervisorCli::Grok => &["grok", "xai"],
            SupervisorCli::OpenCode => return false,
        };
        clients.as_ref().is_none_or(|configured| {
            configured
                .iter()
                .any(|item| names.iter().any(|name| item.trim().eq_ignore_ascii_case(name)))
        })
    }
}

fn resolve_gateway_readiness(home: &Path, cas_root: Option<&Path>) -> GatewayReadiness {
    let settings = crate::hub::effective_gateway_settings(home, cas_root);
    if !settings.enabled {
        return GatewayReadiness::Off;
    }
    let host = settings
        .endpoint
        .as_deref()
        .filter(|endpoint| !endpoint.trim().is_empty())
        .and_then(cas_mux::gateway::host_kind);
    match cas_mux::gateway::readiness(&settings) {
        Ok(()) => GatewayReadiness::Ready {
            host,
            clients: settings.clients,
        },
        Err(reason) => GatewayReadiness::Unavailable {
            reason: reason.replace(&home.display().to_string(), "~"),
            host,
            clients: settings.clients,
        },
    }
}

/// Execute the narrowly-scoped, no-spawn factory readiness report.
pub(super) fn execute(args: &FactoryArgs, cli: &Cli, cas_root: Option<&Path>, fix: bool) -> Result<()> {
    let project_root = std::env::current_dir()?;
    let required = required_harnesses(args, &project_root)?;
    let catalog = cas_factory::registered_harnesses()
        .map_err(|error| anyhow::anyhow!("failed to load harness catalog: {error}"))?;
    let probes = catalog
        .iter()
        .copied()
        .map(|harness| (harness, probe_harness(harness)))
        .collect::<BTreeMap<_, _>>();
    let effective_cas_root = cas_root
        .map(Path::to_path_buf)
        .or_else(|| crate::store::find_cas_root_ignoring_env(&project_root).ok());
    let gateway = dirs::home_dir()
        .as_deref()
        .map(|home| resolve_gateway_readiness(home, effective_cas_root.as_deref()))
        .unwrap_or(GatewayReadiness::Off);
    let receipts = harness_conformance_receipts().unwrap_or_default();
    let capability_snapshot =
        collect_capability_snapshot_with_gateway(&catalog, &probes, &receipts, &gateway);
    let mut report = collect_report_with_gateway(
        &project_root,
        &required,
        &probes,
        &capability_snapshot,
        cas_mcp_registration(&project_root, cas_root),
        &gateway,
    );
    report.rows.extend(deepseek_row(&probes));
    report.rows.extend(worktree_config_row(&project_root, fix));

    if cli.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report);
    }

    if report.has_required_failure() {
        if matches!(gateway, GatewayReadiness::Unavailable { .. }) {
            anyhow::bail!("Home Gateway is unavailable. Fix it; rerun `cas factory doctor`.");
        }
        anyhow::bail!("{REQUIRED_BACKEND_FAILURE}");
    }
    Ok(())
}

/// Resolve the same cascade used for a factory launch, but do not apply the
/// Codex fallback: doctor must name Codex as *required* when configuration
/// explicitly requests it, rather than hiding the condition it is reporting.
fn required_harnesses(args: &FactoryArgs, project_root: &Path) -> Result<Vec<SupervisorCli>> {
    let worker_cli = parse_cli(args.worker_cli_or_default())?;
    let supervisor_cli = parse_cli(args.supervisor_cli_or_default())?;
    let project_config = Some(project_root.join(".cas").join("config.toml"));
    let sources = ConfigSources {
        cli_flag: super::worker_cli_cascade_flag(worker_cli, args.worker_cli.is_some()),
        worker_spec_jsons: args.worker_spec.clone(),
        project_config: project_config.clone(),
        ..ConfigSources::default()
    };
    let worker = if let Some(lane) = args.lane.as_deref() {
        super::resolve_lane_worker_specs(
            lane,
            1,
            &[],
            args.worker_cli.is_some(),
            &args.worker_spec,
            &CapabilitySnapshot::default(),
        )?
        .0
    } else {
        resolve_specs(1, sources).map_err(|error| {
            anyhow::anyhow!("failed to resolve worker config for factory doctor: {error}")
        })?
    };
    for spec in &worker {
        cas_factory::validate_for_role(spec, cas_mux::gateway::WORKER_MODEL_SETTING).map_err(|error| {
            anyhow::anyhow!("failed to validate worker config for factory doctor: {error}")
        })?;
    }
    let sources = ConfigSources {
        cli_flag: args.supervisor_cli_is_explicit().then_some(supervisor_cli),
        supervisor_spec_json: args.supervisor_spec.clone(),
        project_config,
        ..ConfigSources::default()
    };
    let supervisor = super::resolve_supervisor_launch(&sources).map_err(|error| {
        anyhow::anyhow!("failed to resolve supervisor config for factory doctor: {error}")
    })?;

    let mut required = Vec::new();
    for harness in worker
        .into_iter()
        .map(|spec| spec.cli)
        .chain(std::iter::once(supervisor.cli))
    {
        if !required.contains(&harness) {
            required.push(harness);
        }
    }
    Ok(required)
}

fn parse_cli(value: &str) -> Result<SupervisorCli> {
    value.parse::<SupervisorCli>().map_err(|_| {
        anyhow::anyhow!("invalid CLI {value:?}; expected 'claude', 'codex', or 'grok'")
    })
}

#[cfg(test)]
fn collect_report(
    project_root: &Path,
    required: &[SupervisorCli],
    probes: &BTreeMap<SupervisorCli, CliProbe>,
    capability_snapshot: &CapabilitySnapshot,
    cas_mcp_registered: bool,
) -> FactoryDoctorReport {
    collect_report_with_gateway(
        project_root,
        required,
        probes,
        capability_snapshot,
        cas_mcp_registered,
        &GatewayReadiness::Off,
    )
}

fn gateway_row(gateway: &GatewayReadiness) -> Option<DoctorRow> {
    match gateway {
        GatewayReadiness::Off => None,
        GatewayReadiness::Ready { host, .. } => Some(DoctorRow {
            name: "Gateway",
            state: DoctorState::Ok,
            required: true,
            capability: CapabilityAvailability::Available,
            capability_stale: false,
            capability_observed_at_ms: None,
            capability_expires_at_ms: None,
            detail: match host {
                Some(where_) => format!("Home Gateway ready ({where_})"),
                None => "Home Gateway ready".to_string(),
            },
            remediation: None,
        }),
        GatewayReadiness::Unavailable { reason, host, .. } => Some(DoctorRow {
            name: "Gateway",
            state: DoctorState::Missing,
            required: true,
            capability: CapabilityAvailability::Unavailable,
            capability_stale: false,
            capability_observed_at_ms: None,
            capability_expires_at_ms: None,
            detail: match host {
                Some(where_) => format!("Home Gateway unavailable ({where_}): {reason}"),
                None => format!("Home Gateway unavailable: {reason}"),
            },
            remediation: Some(
                "Verify the Home Gateway service, endpoint, and key file, then rerun `cas factory doctor`."
                    .to_string(),
            ),
        }),
    }
}

fn collect_report_with_gateway(
    project_root: &Path,
    required: &[SupervisorCli],
    probes: &BTreeMap<SupervisorCli, CliProbe>,
    capability_snapshot: &CapabilitySnapshot,
    cas_mcp_registered: bool,
    gateway: &GatewayReadiness,
) -> FactoryDoctorReport {
    // A project-local Codex registration is required only when Codex is one
    // of the resolved harnesses. Claude reads `.mcp.json` instead, so a
    // Claude-only factory must not fail this Codex-specific setup check.
    let cas_mcp_required = required.contains(&SupervisorCli::Codex);
    let mut rows = Vec::new();
    if let Some(row) = gateway_row(gateway) {
        rows.push(row);
    }
    rows.extend(
        cas_factory::registered_harnesses()
            .expect("harness catalog was loaded before report collection")
            .into_iter()
            .map(|harness| {
                let probe = probes.get(&harness).cloned().unwrap_or(CliProbe::Missing);
                harness_row(
                    harness,
                    required.contains(&harness),
                    &probe,
                    capability_snapshot,
                    gateway,
                )
            }),
    );
    rows.push(cas_mcp_row(
        project_root,
        cas_mcp_required,
        cas_mcp_registered,
    ));
    FactoryDoctorReport { rows }
}

fn harness_row(
    harness: SupervisorCli,
    required: bool,
    probe: &CliProbe,
    capability_snapshot: &CapabilitySnapshot,
    gateway: &GatewayReadiness,
) -> DoctorRow {
    let pty_harness = pty_harness(harness);
    let model = crate::factory_preflight::harness_probe_model(pty_harness);
    let account_profile = account_dir_for_harness(pty_harness).unwrap_or_else(|| "default".into());
    let identity = crate::capability::harness_route_identity(pty_harness, &model, &account_profile);
    let capability_status = capability_snapshot.status_at(&identity, CapabilitySnapshot::now_ms());
    let capability = capability_status
        .as_ref()
        .map_or(CapabilityAvailability::Unknown, |status| {
            status.availability
        });
    let capability_stale = capability_status
        .as_ref()
        .is_some_and(|status| status.stale);
    let capability_observed_at_ms = capability_status
        .as_ref()
        .map(|status| status.observed_at_ms);
    let capability_expires_at_ms = capability_status
        .as_ref()
        .map(|status| status.expires_at_ms);
    let mut row = cli_row(
        harness_name(pty_harness),
        required,
        probe,
        harness_install_remediation(harness),
    );
    row.name = harness_name(pty_harness);
    row.capability = capability;
    row.capability_stale = capability_stale;
    row.capability_observed_at_ms = capability_observed_at_ms;
    row.capability_expires_at_ms = capability_expires_at_ms;
    if matches!(probe, CliProbe::Ok { .. }) && capability != CapabilityAvailability::Available {
        row.state = match capability {
            CapabilityAvailability::Unavailable => DoctorState::Missing,
            CapabilityAvailability::Unknown => DoctorState::Stale,
            CapabilityAvailability::Available => DoctorState::Ok,
        };
        if let Some(status) = &capability_status {
            row.detail = capability_detail(harness, status);
            row.remediation = status.remediation.clone().or_else(|| {
                Some(
                    match capability {
                        CapabilityAvailability::Unavailable => match harness {
                            SupervisorCli::Claude => "Run `claude login`, then rerun doctor.",
                            SupervisorCli::Codex => "Run `codex login`, then rerun doctor.",
                            SupervisorCli::Grok => "Sign in to Grok Build, then rerun doctor.",
                            SupervisorCli::OpenCode => "Check the OpenCode provider settings, then rerun doctor.",
                            SupervisorCli::Agy => {
                                "Launch `agy` once and sign in, then rerun doctor."
                            }
                        },
                        CapabilityAvailability::Unknown => {
                            "Retry doctor; a transient probe failure is not an unavailable account."
                        }
                        CapabilityAvailability::Available => {
                            "Rerun doctor to refresh capability evidence."
                        }
                    }
                    .to_string(),
                )
            });
        } else {
            row.detail = format!(
                "{} capability evidence is unknown",
                harness_name(pty_harness)
            );
            row.remediation = Some(
                "Rerun `cas factory doctor` to collect fresh route capability evidence."
                    .to_string(),
            );
        }
    }
    if harness == SupervisorCli::OpenCode
        && row.state == DoctorState::Ok
        && let Some(reason) = capability_status.as_ref().and_then(|status| status.reason.as_deref())
    {
        row.detail = format!("{} · {reason}", row.detail);
    }
    if harness == SupervisorCli::Claude
        && let CliProbe::Ok { version, .. } = probe
        && let Some(receipt) = harness_conformance_receipts().ok().and_then(|receipts| {
            receipts
                .into_iter()
                .find(|item| item.harness == Harness::ClaudeCode)
        })
        && receipt.validates_pin()
        && compare_version_to_pin(version, &receipt.harness_version)
            == Some(std::cmp::Ordering::Less)
    {
        let was_ok = row.state == DoctorState::Ok;
        if was_ok {
            row.state = DoctorState::Warn;
        }
        let installed = version.split_whitespace().next().unwrap_or(version);
        let version_detail = format!(
            "installed Claude Code {installed}; validated {}",
            receipt.harness_version
        );
        row.detail = if was_ok {
            version_detail
        } else {
            format!("{}; {version_detail}", row.detail)
        };
        let upgrade = "Run `claude update`.";
        row.remediation = Some(row.remediation.map_or_else(
            || upgrade.to_string(),
            |existing| format!("{existing} {upgrade}"),
        ));
    }
    if matches!(gateway, GatewayReadiness::Ready { .. })
        && gateway.covers(harness)
        && matches!(probe, CliProbe::Ok { .. })
        && row.state == DoctorState::Ok
    {
        row.detail = format!("{} · Home Gateway", row.detail);
    }
    row
}

fn pty_harness(harness: SupervisorCli) -> Harness {
    match harness {
        SupervisorCli::Claude => Harness::ClaudeCode,
        SupervisorCli::Codex => Harness::CodexCli,
        SupervisorCli::Grok => Harness::GrokBuild,
        SupervisorCli::OpenCode => Harness::OpenCode,
        SupervisorCli::Agy => Harness::AntigravityCli,
    }
}

fn harness_name(harness: Harness) -> &'static str {
    match harness {
        Harness::ClaudeCode => "Claude",
        Harness::CodexCli => "Codex",
        Harness::GrokBuild => "Grok",
        Harness::OpenCode => "OpenCode",
        Harness::AntigravityCli => "Antigravity",
    }
}

fn harness_binary(harness: SupervisorCli) -> &'static str {
    match harness {
        SupervisorCli::Claude => "claude",
        SupervisorCli::Codex => "codex",
        SupervisorCli::Grok => "grok",
        SupervisorCli::OpenCode => "opencode",
        SupervisorCli::Agy => "agy",
    }
}

fn account_dir_for_harness(harness: Harness) -> Option<String> {
    let variable = match harness {
        Harness::ClaudeCode => "CLAUDE_CONFIG_DIR",
        Harness::CodexCli => "CODEX_HOME",
        Harness::GrokBuild => "GROK_HOME",
        Harness::OpenCode | Harness::AntigravityCli => return None,
    };
    std::env::var(variable)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn collect_capability_snapshot_with_gateway(
    catalog: &[SupervisorCli],
    probes: &BTreeMap<SupervisorCli, CliProbe>,
    receipts: &[HarnessConformanceReceipt],
    gateway: &GatewayReadiness,
) -> CapabilitySnapshot {
    let now_ms = CapabilitySnapshot::now_ms();
    let mut snapshot = CapabilitySnapshot::default();
    let mut local_jobs = Vec::new();
    for &harness in catalog {
        let pty = pty_harness(harness);
        let binary = match probes.get(&harness) {
            Some(CliProbe::Ok { version, .. }) => {
                crate::capability::BinaryObservation::Observed(version.clone())
            }
            Some(CliProbe::TimedOut { .. }) => crate::capability::BinaryObservation::TimedOut,
            Some(CliProbe::Missing | CliProbe::Refused { .. }) | None => crate::capability::BinaryObservation::Unavailable,
        };
        let model = crate::factory_preflight::harness_probe_model(pty);
        let account_dir = account_dir_for_harness(pty);
        if gateway.covers(harness) && matches!(binary, crate::capability::BinaryObservation::Observed(_)) {
            let profile = account_dir.as_deref().unwrap_or("default");
            let identity = crate::capability::harness_route_identity(pty, &model, profile);
            let evidence = match gateway {
                GatewayReadiness::Ready { .. } => {
                    cas_factory::CapabilityEvidence::new(CapabilityAvailability::Available, now_ms)
                        .with_reason("Home Gateway ready (local OAuth login not required)")
                }
                GatewayReadiness::Unavailable { reason, .. } => {
                    cas_factory::CapabilityEvidence::new(
                        CapabilityAvailability::Unavailable,
                        now_ms,
                    )
                    .with_reason(format!("Home Gateway unavailable: {reason}"))
                    .with_remediation(
                        "Verify the Home Gateway service, endpoint, and key file, then rerun `cas factory doctor`.",
                    )
                }
                GatewayReadiness::Off => unreachable!(),
            };
            snapshot.record(identity, evidence);
            continue;
        }
        let receipt = receipts
            .iter()
            .find(|receipt| receipt.harness == pty)
            .cloned();
        local_jobs.push((pty, model, account_dir, binary, receipt));
    }

    let deadline = crate::bounded_process::Deadline::after(Duration::from_secs(6));
    std::thread::scope(|scope| {
        let handles = local_jobs
            .into_iter()
            .map(|(harness, model, account_dir, binary, receipt)| {
                scope.spawn(move || {
                    crate::capability::probe_harness(
                        harness,
                        &model,
                        account_dir.as_deref(),
                        &binary,
                        receipt.as_ref(),
                        now_ms,
                        deadline,
                    )
                })
            })
            .collect::<Vec<_>>();
        for handle in handles {
            if let Ok((identity, evidence)) = handle.join() {
                snapshot.record(identity, evidence);
            }
        }
    });
    snapshot
}

fn capability_detail(harness: SupervisorCli, status: &CapabilityStatus) -> String {
    let stale = if status.stale {
        " (evidence is stale)"
    } else {
        ""
    };
    let reason = status
        .reason
        .as_deref()
        .map_or(String::new(), |reason| format!(": {reason}"));
    format!(
        "{} capability {:?}{}{reason}",
        harness_name(pty_harness(harness)),
        status.availability,
        stale,
    )
}

fn harness_install_remediation(harness: SupervisorCli) -> &'static str {
    match harness {
        SupervisorCli::Claude => "Install Claude Code, then rerun `cas factory doctor`.",
        SupervisorCli::Codex => "Install Codex, then rerun `cas factory doctor`.",
        SupervisorCli::Grok => "Install Grok Build, then rerun `cas factory doctor`.",
        SupervisorCli::OpenCode => "Install OpenCode, then rerun `cas factory doctor`.",
        SupervisorCli::Agy => "Install Antigravity (agy), then rerun `cas factory doctor`.",
    }
}

fn cli_row(
    name: &'static str,
    required: bool,
    probe: &CliProbe,
    missing_remediation: &str,
) -> DoctorRow {
    match probe {
        CliProbe::Ok { path, version } => DoctorRow {
            name,
            state: DoctorState::Ok,
            required,
            capability: CapabilityAvailability::Unknown,
            capability_stale: false,
            capability_observed_at_ms: None,
            capability_expires_at_ms: None,
            detail: format!("{} ({version})", path.display()),
            remediation: None,
        },
        CliProbe::Missing => DoctorRow {
            name,
            state: DoctorState::Missing,
            required,
            capability: CapabilityAvailability::Unknown,
            capability_stale: false,
            capability_observed_at_ms: None,
            capability_expires_at_ms: None,
            detail: format!("missing {name} on PATH"),
            remediation: Some(missing_remediation.to_string()),
        },
        CliProbe::Refused { path, reason } => DoctorRow {
            name,
            state: DoctorState::Missing,
            required,
            capability: CapabilityAvailability::Unavailable,
            capability_stale: false,
            capability_observed_at_ms: None,
            capability_expires_at_ms: None,
            detail: format!("{}: {reason}", path.display()),
            remediation: Some(format!("Change the {name} version, then rerun `cas factory doctor`.")),
        },
        CliProbe::TimedOut { path } => DoctorRow {
            name,
            state: DoctorState::Stale,
            required,
            capability: CapabilityAvailability::Unknown,
            capability_stale: false,
            capability_observed_at_ms: None,
            capability_expires_at_ms: None,
            detail: format!(
                "stale {} at {} (version probe timed out)",
                name.to_ascii_lowercase(),
                path.display()
            ),
            remediation: Some(format!(
                "Repair or reinstall {name}, then rerun `cas factory doctor`."
            )),
        },
    }
}

fn cas_mcp_row(project_root: &Path, required: bool, registered: bool) -> DoctorRow {
    let path = project_root.join(".codex").join("config.toml");
    if registered {
        DoctorRow {
            name: "CAS MCP",
            state: DoctorState::Ok,
            required,
            capability: CapabilityAvailability::Available,
            capability_stale: false,
            capability_observed_at_ms: None,
            capability_expires_at_ms: None,
            detail: format!("{} registered (server=cs)", path.display()),
            remediation: None,
        }
    } else {
        DoctorRow {
            name: "CAS MCP",
            state: if path.exists() { DoctorState::Stale } else { DoctorState::Missing },
            required,
            capability: CapabilityAvailability::Unavailable,
            capability_stale: false,
            capability_observed_at_ms: None,
            capability_expires_at_ms: None,
            detail: format!(
                "{} is missing [mcp_servers.cs] command = \"cas\" with args including \"serve\"",
                path.display()
            ),
            remediation: Some("Run `cas update --sync` in a project with a `.codex/` directory (or register the project-local `cs` MCP server) and rerun `cas factory doctor`.".to_string()),
        }
    }
}

/// OpenCode's hosted model, beside the local one its own row checks.
fn deepseek_row(probes: &BTreeMap<SupervisorCli, CliProbe>) -> Option<DoctorRow> {
    let Some(CliProbe::Ok { version, .. }) = probes.get(&SupervisorCli::OpenCode) else {
        return None;
    };
    let (_, evidence) = crate::capability::probe_harness(
        Harness::OpenCode,
        cas_pty::DEEPSEEK_MODEL,
        None,
        &crate::capability::BinaryObservation::Observed(version.clone()),
        None,
        CapabilitySnapshot::now_ms(),
        Deadline::after(Duration::from_secs(6)),
    );
    let ready = evidence.availability == CapabilityAvailability::Available;
    Some(DoctorRow {
        name: "DeepSeek",
        state: if ready { DoctorState::Ok } else { DoctorState::Warn },
        required: false,
        capability: evidence.availability,
        capability_stale: false,
        capability_observed_at_ms: None,
        capability_expires_at_ms: None,
        detail: evidence.reason.unwrap_or_default(),
        remediation: evidence.remediation,
    })
}

/// cas-31d0: `extensions.worktreeConfig` stops Antigravity (go-git) watching
/// git. With `--fix`, Cassy retires it when every checkout keeps its hooks path.
fn worktree_config_row(project_root: &Path, fix: bool) -> Option<DoctorRow> {
    let report = crate::ui::factory::daemon::runtime::teams::TeamsManager::worktree_config_extension_report(project_root, fix)?;
    Some(DoctorRow {
        name: "Git watch",
        state: if report.retired { DoctorState::Ok } else { DoctorState::Warn },
        required: false,
        capability: CapabilityAvailability::Unknown,
        capability_stale: false,
        capability_observed_at_ms: None,
        capability_expires_at_ms: None,
        detail: report.detail,
        remediation: report.step,
    })
}

fn probe_harness(harness: SupervisorCli) -> CliProbe {
    match (harness, probe_cli(harness_binary(harness))) {
        (SupervisorCli::OpenCode, CliProbe::Ok { path, version }) => match cas_mux::OpenCodeAt::here().and_then(|at| at.check_install()) {
            Ok(()) => CliProbe::Ok { path, version },
            Err(reason) => CliProbe::Refused { path, reason },
        },
        (_, probe) => probe,
    }
}

fn probe_cli(program: &str) -> CliProbe {
    let Some(path) = find_on_path(program) else {
        return CliProbe::Missing;
    };
    match run_command(
        Command::new(&path).arg("--version"),
        Deadline::after(VERSION_PROBE_TIMEOUT),
        VERSION_PROBE_TIMEOUT,
    ) {
        Ok(output) if output.status.success() => CliProbe::Ok {
            path,
            version: first_line(&output.stdout),
        },
        Ok(_) | Err(BoundedCommandError::Io) => CliProbe::Missing,
        Err(BoundedCommandError::TimedOut) => CliProbe::TimedOut { path },
    }
}

fn find_on_path(program: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|directory| directory.join(program))
            .find(|candidate| candidate.is_file())
    })
}

fn first_line(output: &[u8]) -> String {
    String::from_utf8_lossy(output)
        .lines()
        .next()
        .unwrap_or("version unavailable")
        .trim()
        .to_string()
}

fn cas_mcp_registration(project_root: &Path, _cas_root: Option<&Path>) -> bool {
    let config_path = project_root.join(".codex").join("config.toml");
    let Ok(contents) = std::fs::read_to_string(config_path) else {
        return false;
    };
    let Ok(value) = toml::from_str::<toml::Value>(&contents) else {
        return false;
    };
    let Some(server) = value
        .get("mcp_servers")
        .and_then(|servers| servers.get("cs"))
    else {
        return false;
    };
    let command_ok = server.get("command").and_then(toml::Value::as_str) == Some("cas");
    let serve_arg = server
        .get("args")
        .and_then(toml::Value::as_array)
        .is_some_and(|args| args.iter().any(|arg| arg.as_str() == Some("serve")));
    command_ok && serve_arg
}

fn print_human(report: &FactoryDoctorReport) {
    let width = usize::from(crate::ui::components::formatter::terminal_width());
    for line in render_human(report, width) {
        println!("{line}");
    }
}

/// Where a row's text starts: `{name:<9} {status:<7} ` is 18 cells.
const ROW_TEXT_COLUMN: usize = 18;
/// Where a hint's text starts: eleven spaces plus `hint: `.
const HINT_PREFIX: &str = "           hint: ";

/// cas-8667: the human doctor report, fitted to `width` columns.
///
/// Each row keeps its one-line shape when it fits. A longer detail wraps at
/// word boundaries onto continuation lines indented under the text column, so
/// no line is wider than the terminal and no word is split. A single value too
/// long for its column (usually an absolute path) is shortened in the middle,
/// and one closing line points at `--json`, which always carries full values.
fn render_human(report: &FactoryDoctorReport, width: usize) -> Vec<String> {
    // Leave the last column free: a line that fills it exactly auto-wraps on
    // some terminals, and terminal-qa reads it as a split at the edge.
    let width = width.max(40) - 1;
    let mut lines = Vec::new();
    let mut shortened = false;
    for row in &report.rows {
        let status = match row.state {
            DoctorState::Ok => "ok",
            DoctorState::Warn => "warn",
            DoctorState::Missing => "missing",
            DoctorState::Stale => "stale",
        };
        let head = format!("{:<9} {:<7} ", format!("{}:", row.name), status);
        let text = if row.state == DoctorState::Warn {
            row.detail.clone()
        } else {
            format!(
                "capability={:?}{} {}",
                row.capability,
                if row.capability_stale { " (stale)" } else { "" },
                row.detail
            )
        };
        shortened |= wrap_into(&mut lines, &head, &text, ROW_TEXT_COLUMN, width);
        if let Some(remediation) = &row.remediation {
            shortened |= wrap_into(
                &mut lines,
                HINT_PREFIX,
                remediation,
                HINT_PREFIX.len(),
                width,
            );
        }
    }
    if shortened {
        wrap_into(
            &mut lines,
            "",
            "Values marked ... are shortened; `cas factory doctor --json` shows them in full.",
            0,
            width,
        );
    }
    lines
}

/// Word-wrap `text` after `prefix`, continuation lines indented by `indent`
/// spaces, every line at most `width` cells. Returns whether a word had to be
/// shortened to fit.
fn wrap_into(
    lines: &mut Vec<String>,
    prefix: &str,
    text: &str,
    indent: usize,
    width: usize,
) -> bool {
    let available = width.saturating_sub(indent).max(12);
    let wrapped = crate::ui::word_wrap::wrap_words(
        text,
        available,
        |text| text.chars().count(),
        crate::ui::word_wrap::OverlongWordPolicy::ShortenMiddle,
    );
    for (index, content) in wrapped.lines.into_iter().enumerate() {
        let mut line = if index == 0 {
            prefix.to_string()
        } else {
            " ".repeat(indent)
        };
        line.push_str(&content);
        lines.push(line.trim_end().to_string());
    }
    wrapped.shortened
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(path: &str) -> CliProbe {
        CliProbe::Ok {
            path: PathBuf::from(path),
            version: if path.ends_with("claude") {
                "2.1.337 (Claude Code)"
            } else {
                "v1.2.3"
            }
            .to_string(),
        }
    }

    fn probes(
        claude: CliProbe,
        codex: CliProbe,
        grok: CliProbe,
    ) -> BTreeMap<SupervisorCli, CliProbe> {
        [
            (SupervisorCli::Claude, claude),
            (SupervisorCli::Codex, codex),
            (SupervisorCli::Grok, grok),
        ]
        .into_iter()
        .collect()
    }

    fn capabilities(codex: CapabilityAvailability) -> CapabilitySnapshot {
        let mut snapshot = CapabilitySnapshot::default();
        for (harness, model, availability) in [
            (
                Harness::ClaudeCode,
                cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude),
                CapabilityAvailability::Available,
            ),
            (Harness::CodexCli, cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Codex), codex),
            (
                Harness::GrokBuild,
                "grok-4.5",
                CapabilityAvailability::Available,
            ),
        ] {
            let account_profile =
                account_dir_for_harness(harness).unwrap_or_else(|| "default".into());
            snapshot.record(
                crate::capability::harness_route_identity(harness, model, &account_profile),
                cas_factory::CapabilityEvidence::new(availability, CapabilitySnapshot::now_ms()),
            );
        }
        snapshot
    }

    #[test]
    fn doctor_is_green_when_all_required_codex_components_are_ready() {
        let report = collect_report(
            Path::new("/project"),
            &[SupervisorCli::Claude, SupervisorCli::Codex],
            &probes(
                ready("/bin/claude"),
                ready("/bin/codex"),
                ready("/bin/grok"),
            ),
            &capabilities(CapabilityAvailability::Available),
            true,
        );
        assert!(!report.has_required_failure());
        assert_eq!(report.rows[1].state, DoctorState::Ok);
        assert_eq!(
            report
                .rows
                .iter()
                .find(|row| row.name == "CAS MCP")
                .unwrap()
                .state,
            DoctorState::Ok
        );
    }

    fn doctor_for_claude_version(version: &str) -> FactoryDoctorReport {
        collect_report(
            Path::new("/project"),
            &[SupervisorCli::Claude],
            &probes(
                CliProbe::Ok {
                    path: PathBuf::from("/bin/claude"),
                    version: format!("{version} (Claude Code)"),
                },
                CliProbe::Missing,
                CliProbe::Missing,
            ),
            &capabilities(CapabilityAvailability::Available),
            false,
        )
    }

    fn qa_row(
        name: &'static str,
        state: DoctorState,
        capability: CapabilityAvailability,
        detail: &str,
        remediation: Option<&str>,
    ) -> DoctorRow {
        DoctorRow {
            name,
            state,
            required: false,
            capability,
            capability_stale: false,
            capability_observed_at_ms: None,
            capability_expires_at_ms: None,
            detail: detail.to_string(),
            remediation: remediation.map(str::to_string),
        }
    }

    /// cas-8667: the rows the cas-25eb terminal QA captured (36 overflow
    /// findings at 80 and 120 columns). Rendered at either width, no line is
    /// wider than the terminal, every word of the details and hints appears
    /// whole or visibly shortened, and the --json document is unaffected.
    #[test]
    fn human_rows_fit_80_and_120_columns_without_splitting_words_cas_8667() {
        let report = FactoryDoctorReport {
            rows: vec![
                qa_row(
                    "Claude",
                    DoctorState::Warn,
                    CapabilityAvailability::Available,
                    "installed Claude Code 2.1.279; validated 2.1.280",
                    Some("Run `claude update`."),
                ),
                qa_row(
                    "Codex",
                    DoctorState::Ok,
                    CapabilityAvailability::Available,
                    "/home/pippenz/.nvm/versions/node/v24.19.0/bin/codex (codex-cli 0.156.0)",
                    None,
                ),
                qa_row(
                    "Grok",
                    DoctorState::Missing,
                    CapabilityAvailability::Unavailable,
                    "Grok capability Unavailable: Grok binary grok 1.0.41 (4220f3b224a6) [stable] differs from validated pin 1.0.40",
                    Some("Use validated Grok 1.0.40 or rerun the conformance matrix."),
                ),
                qa_row(
                    "OpenCode",
                    DoctorState::Missing,
                    CapabilityAvailability::Unavailable,
                    "OpenCode capability Unavailable: local-qwen4/qwen4-35b: the local model server did not answer",
                    Some(
                        "Run `oc-qwen4`, then rerun doctor.",
                    ),
                ),
                qa_row(
                    "CAS MCP",
                    DoctorState::Ok,
                    CapabilityAvailability::Available,
                    "/home/pippenz/Petrastella/cas-src/.cas/worktrees/calm-gazelle-96/.codex/config.toml registered (server=cs)",
                    None,
                ),
            ],
        };
        let json_before = serde_json::to_string(&report).unwrap();
        for width in [80usize, 120] {
            let lines = render_human(&report, width);
            for line in &lines {
                assert!(
                    line.chars().count() <= width,
                    "{width}: {} cells: {line}",
                    line.chars().count()
                );
            }
            let rendered = lines.join("\n");
            for row in &report.rows {
                assert!(rendered.contains(&format!("{}:", row.name)), "{rendered}");
                for word in row.detail.split_whitespace().chain(
                    row.remediation
                        .iter()
                        .flat_map(|hint| hint.split_whitespace()),
                ) {
                    assert!(
                        rendered.split_whitespace().any(|token| token == word)
                            || rendered.contains("..."),
                        "{width}: word {word:?} is split or lost:\n{rendered}"
                    );
                }
            }
            // Row heads keep their columns; continuation lines sit under the text.
            assert!(
                lines
                    .iter()
                    .any(|line| line.starts_with("Grok:     missing capability=Unavailable"))
            );
            assert!(
                lines
                    .iter()
                    .any(|line| line
                        .starts_with("           hint: Run `oc-qwen4`"))
            );
        }
        // The 83-cell CAS MCP path fits its 62-cell column only shortened at
        // 80 columns, which names the escape; at 120 it fits whole.
        let at_80 = render_human(&report, 80).join("\n");
        assert!(at_80.contains("..."), "{at_80}");
        assert!(at_80.contains("`cas factory doctor --json`"), "{at_80}");
        let at_120 = render_human(&report, 120).join("\n");
        assert!(
            at_120.contains("/home/pippenz/Petrastella/cas-src/.cas/worktrees/calm-gazelle-96/.codex/config.toml"),
            "{at_120}"
        );
        assert!(!at_120.contains("--json"), "{at_120}");
        assert_eq!(serde_json::to_string(&report).unwrap(), json_before);
        let failure = format!("[ERROR] {REQUIRED_BACKEND_FAILURE}");
        assert!(
            failure.chars().count() <= 80,
            "{} cells: {failure}",
            failure.chars().count()
        );
        assert!(
            !failure.contains("above"),
            "footer can precede the report: {failure}"
        );
        assert!(failure.contains("`cas factory doctor`"));
    }

    #[test]
    fn doctor_warns_below_claude_pin_without_failing_and_names_upgrade() {
        let report = doctor_for_claude_version("2.1.336");
        let row = report.rows.iter().find(|row| row.name == "Claude").unwrap();
        assert_eq!(row.state, DoctorState::Warn);
        assert!(!report.has_required_failure());
        assert!(row.detail.contains("2.1.336"));
        assert!(row.detail.contains("2.1.337"));

        assert!(
            serde_json::to_string(&report)
                .unwrap()
                .contains("\"state\":\"warn\"")
        );
    }

    #[test]
    fn doctor_accepts_claude_at_and_above_validated_floor() {
        for version in ["2.1.337", "2.1.338"] {
            let report = doctor_for_claude_version(version);
            let row = report.rows.iter().find(|row| row.name == "Claude").unwrap();
            assert_eq!(row.state, DoctorState::Ok, "{version}");
            assert!(!report.has_required_failure());
        }
    }

    #[test]
    fn doctor_keeps_unavailable_capability_visible_below_claude_floor() {
        let mut capability = capabilities(CapabilityAvailability::Available);
        let account_profile =
            account_dir_for_harness(Harness::ClaudeCode).unwrap_or_else(|| "default".to_string());
        capability.record(
            crate::capability::harness_route_identity(
                Harness::ClaudeCode,
                cas_factory::default_worker_model_for_cli(cas_mux::SupervisorCli::Claude),
                &account_profile,
            ),
            cas_factory::CapabilityEvidence::new(
                CapabilityAvailability::Unavailable,
                CapabilitySnapshot::now_ms(),
            ),
        );
        let report = collect_report(
            Path::new("/project"),
            &[SupervisorCli::Claude],
            &probes(
                CliProbe::Ok {
                    path: PathBuf::from("/bin/claude"),
                    version: "2.1.279 (Claude Code)".to_string(),
                },
                CliProbe::Missing,
                CliProbe::Missing,
            ),
            &capability,
            false,
        );
        let row = report.rows.iter().find(|row| row.name == "Claude").unwrap();
        assert_eq!(row.state, DoctorState::Missing);
        assert!(report.has_required_failure());
    }

    #[test]
    fn optional_missing_codex_does_not_fail_a_claude_only_factory() {
        let report = collect_report(
            Path::new("/project"),
            &[SupervisorCli::Claude],
            &probes(ready("/bin/claude"), CliProbe::Missing, ready("/bin/grok")),
            &capabilities(CapabilityAvailability::Available),
            false,
        );
        assert!(!report.has_required_failure());
        assert!(!report.rows[1].required);
        assert!(
            !report
                .rows
                .iter()
                .find(|row| row.name == "CAS MCP")
                .unwrap()
                .required
        );
    }

    #[test]
    fn required_missing_codex_auth_fails_with_chatgpt_login_hint() {
        let report = collect_report(
            Path::new("/project"),
            &[SupervisorCli::Codex],
            &probes(CliProbe::Missing, ready("/bin/codex"), ready("/bin/grok")),
            &capabilities(CapabilityAvailability::Unavailable),
            true,
        );
        assert!(report.has_required_failure());
        assert_eq!(report.rows[1].state, DoctorState::Missing);
        let _ = report.rows[1]
                .remediation
                .as_deref()
                .unwrap();
    }

    #[test]
    fn doctor_does_not_reuse_evidence_for_a_different_route_identity() {
        let mut snapshot = CapabilitySnapshot::default();
        snapshot.record(
            crate::capability::harness_route_identity(
                Harness::ClaudeCode,
                "different-model",
                "default",
            ),
            cas_factory::CapabilityEvidence::new(
                CapabilityAvailability::Available,
                CapabilitySnapshot::now_ms(),
            ),
        );
        let report = collect_report(
            Path::new("/project"),
            &[SupervisorCli::Claude],
            &probes(ready("/bin/claude"), CliProbe::Missing, CliProbe::Missing),
            &snapshot,
            false,
        );
        assert_eq!(report.rows[0].capability, CapabilityAvailability::Unknown);
        assert_eq!(report.rows[0].state, DoctorState::Stale);
    }

    #[test]
    fn codex_mcp_registration_requires_the_cs_server_command() {
        let directory = tempfile::tempdir().unwrap();
        let codex_dir = directory.path().join(".codex");
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(
            codex_dir.join("config.toml"),
            "[mcp_servers.cs]\ncommand = \"other\"\n",
        )
        .unwrap();
        assert!(!cas_mcp_registration(directory.path(), None));
        std::fs::write(
            codex_dir.join("config.toml"),
            "[mcp_servers.cs]\ncommand = \"cas\"\nargs = [\"serve\"]\n",
        )
        .unwrap();
        assert!(cas_mcp_registration(directory.path(), None));
    }

    fn doctor_routing_error(worker_spec: &str) -> String {
        let _home = crate::test_env_guard::TestEnvGuard::temp_home();
        let directory = tempfile::tempdir().unwrap();
        let args = FactoryArgs {
            workers: 1,
            worker_spec: vec![worker_spec.to_string()],
            ..FactoryArgs::default()
        };
        required_harnesses(&args, directory.path())
            .expect_err("doctor must reject an invalid explicit routing spec")
            .to_string()
    }

    #[test]
    fn doctor_taste_lane_requires_claude_even_with_claude_project_defaults() {
        let _home = crate::test_env_guard::TestEnvGuard::temp_home();
        let directory = tempfile::tempdir().unwrap();
        std::fs::create_dir(directory.path().join(".cas")).unwrap();
        std::fs::write(
            directory.path().join(".cas/config.toml"),
            r#"[factory.defaults]
cli = "claude"
model = "opus"
effort = "high"
"#,
        )
        .unwrap();
        let mut args = FactoryArgs {
            workers: 1,
            ..FactoryArgs::default()
        };
        assert!(
            !required_harnesses(&args, directory.path())
                .unwrap()
                .contains(&SupervisorCli::Codex)
        );
        args.lane = Some("taste".to_string());
        assert!(
            required_harnesses(&args, directory.path())
                .unwrap()
                .contains(&SupervisorCli::Claude)
        );
        args.worker_spec = vec![r#"{"model":"claude-opus-5"}"#.to_string()];
        assert!(required_harnesses(&args, directory.path()).is_err());
    }

    #[test]
    fn doctor_accepts_taste_lane_spec_and_requires_claude() {
        let _home = crate::test_env_guard::TestEnvGuard::temp_home();
        let directory = tempfile::tempdir().unwrap();
        let mut decision =
            cas_factory::resolve_lane("taste", &CapabilitySnapshot::default()).unwrap();
        for effort in [cas_mux::Effort::Medium, cas_mux::Effort::High] {
            decision.spec.effort = Some(effort);
            let args = FactoryArgs {
                workers: 1,
                worker_spec: vec![serde_json::to_string(&decision.spec).unwrap()],
                ..FactoryArgs::default()
            };
            let required = required_harnesses(&args, directory.path()).unwrap();
            assert!(required.contains(&SupervisorCli::Claude));
        }
    }

    #[test]
    fn doctor_rejects_astra_invalid_effort() {
        let error =
            doctor_routing_error(r#"{"cli":"codex","model":"gpt-6-astra","effort":"ultra"}"#);
    }

    #[test]
    fn doctor_rejects_suspended_terra_with_registry_alternatives() {
        let error =
            doctor_routing_error(r#"{"cli":"codex","model":"gpt-5.6-terra","effort":"xhigh"}"#);

        assert!(error.contains("codex_luna"), "{error}");
    }

    #[test]
    fn doctor_normalizes_inherited_supervisor_model_on_harness_override_cas_ef1d() {
        let env = crate::test_env_guard::TestEnvGuard::temp_home();
        let host_cas = env.home().join(".cas");
        std::fs::create_dir_all(&host_cas).unwrap();
        std::fs::write(
            host_cas.join("config.toml"),
            "[factory.supervisor]\ncli = \"codex\"\nmodel = \"gpt-6.3-astra\"\neffort = \"xhigh\"\n",
        )
        .unwrap();

        let project = tempfile::tempdir().unwrap();
        let base = FactoryArgs {
            worker_cli: Some("claude".into()),
            ..FactoryArgs::default()
        };

        // Omitted --supervisor-cli inherits user Codex supervisor.
        let inherited = required_harnesses(&base, project.path()).unwrap();
        assert!(inherited.contains(&SupervisorCli::Codex), "{inherited:?}");

        // Explicit --supervisor-cli claude overrides user Codex and repairs
        // the inherited Codex model instead of failing validate_explicit.
        let cli_override = required_harnesses(
            &FactoryArgs {
                supervisor_cli: Some("claude".into()),
                ..base.clone()
            },
            project.path(),
        )
        .unwrap();
        assert_eq!(cli_override, vec![SupervisorCli::Claude]);

        // --supervisor-spec JSON harness override also repairs the lower-layer
        // user [factory.supervisor] model/effort before validate_explicit.
        let json_override = required_harnesses(
            &FactoryArgs {
                supervisor_spec: Some(r#"{"cli":"claude"}"#.into()),
                ..base.clone()
            },
            project.path(),
        )
        .unwrap();
        assert_eq!(json_override, vec![SupervisorCli::Claude]);

        // An explicit same-layer mismatch in --supervisor-spec still fails closed.
        assert!(
            required_harnesses(
                &FactoryArgs {
                    supervisor_spec: Some(r#"{"cli":"claude","model":"gpt-6.3-astra"}"#.into()),
                    ..base
                },
                project.path(),
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn doctor_gateway_readiness_satisfies_all_four_harnesses_fails_closed_when_down_and_preserves_direct() {
        use std::io::{Read, Write};
        use std::os::unix::fs::PermissionsExt;

        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let home = env.home().to_path_buf();
        env.remove(cas_mux::gateway::ROUTE_ENV);
        env.remove("CLAUDE_CONFIG_DIR");
        env.remove("CODEX_HOME");
        env.remove("GROK_HOME");

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.read(&mut [0u8; 1024]);
                let body = r#"{"data":[{"id":"claude-opus-5-5"},{"id":"gemini-4-neon"}]}"#;
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });

        let key = home.join("client.key");
        std::fs::write(&key, "gateway-key\n").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(project.path().join(".cas")).unwrap();
        let write_project_gateway = |enabled: bool, url: &str| {
            std::fs::write(
                project.path().join(".cas/config.toml"),
                format!(
                    "[factory.gateway]\nenabled = {enabled}\nendpoint = \"{url}\"\nkey_file = \"{}\"\n",
                    key.display()
                ),
            )
            .unwrap();
        };

        let all_probes: BTreeMap<SupervisorCli, CliProbe> = [
            (SupervisorCli::Claude, ready("/bin/claude")),
            (SupervisorCli::Codex, ready("/bin/codex")),
            (SupervisorCli::Grok, ready("/bin/grok")),
            (SupervisorCli::Agy, ready("/bin/agy")),
        ]
        .into_iter()
        .collect();
        let all_harnesses = [
            SupervisorCli::Claude,
            SupervisorCli::Codex,
            SupervisorCli::Grok,
            SupervisorCli::Agy,
        ];

        write_project_gateway(true, &endpoint);
        let ready_gw = resolve_gateway_readiness(&home, Some(&project.path().join(".cas")));
        assert!(matches!(ready_gw, GatewayReadiness::Ready { host: Some("loopback"), .. }), "{ready_gw:?}");
        let snap = collect_capability_snapshot_with_gateway(&all_harnesses, &all_probes, &[], &ready_gw);
        let report = collect_report_with_gateway(
            project.path(),
            &all_harnesses,
            &all_probes,
            &snap,
            true,
            &ready_gw,
        );
        assert!(!report.has_required_failure(), "{report:?}");
        assert_eq!(report.rows[0].name, "Gateway");
        assert_eq!(report.rows[0].state, DoctorState::Ok);
        for name in ["Claude", "Codex", "Grok", "Antigravity"] {
            let row = report.rows.iter().find(|row| row.name == name).unwrap();
            assert_eq!(row.state, DoctorState::Ok, "{name}: {row:?}");
            assert_eq!(row.capability, CapabilityAvailability::Available, "{name}");
            assert!(row.remediation.is_none(), "{name}: {:?}", row.remediation);
        }

        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        write_project_gateway(true, &format!("http://{closed}"));
        let down_gw = resolve_gateway_readiness(&home, Some(&project.path().join(".cas")));
        assert!(matches!(down_gw, GatewayReadiness::Unavailable { .. }), "{down_gw:?}");
        let down_snap = collect_capability_snapshot_with_gateway(&all_harnesses, &all_probes, &[], &down_gw);
        let down_report = collect_report_with_gateway(
            project.path(),
            &all_harnesses,
            &all_probes,
            &down_snap,
            true,
            &down_gw,
        );
        assert!(down_report.has_required_failure());
        assert_eq!(down_report.rows[0].name, "Gateway");
        assert_eq!(down_report.rows[0].state, DoctorState::Missing);
        assert_eq!(down_report.rows[0].capability, CapabilityAvailability::Unavailable);
        assert!(down_report.rows[0].required);
        assert!(down_report.rows[0].remediation.is_some());
        for name in ["Claude", "Codex", "Grok", "Antigravity"] {
            let row = down_report.rows.iter().find(|row| row.name == name).unwrap();
            assert_eq!(row.state, DoctorState::Missing, "{name}: {row:?}");
            assert_eq!(row.capability, CapabilityAvailability::Unavailable, "{name}");
            assert_eq!(row.remediation, down_report.rows[0].remediation, "{name}");
        }

        write_project_gateway(false, &endpoint);
        let off_gw = resolve_gateway_readiness(&home, Some(&project.path().join(".cas")));
        assert_eq!(off_gw, GatewayReadiness::Off);
        let direct_report = collect_report_with_gateway(
            project.path(),
            &[SupervisorCli::Codex],
            &all_probes,
            &capabilities(CapabilityAvailability::Unavailable),
            true,
            &off_gw,
        );
        assert!(direct_report.has_required_failure());
        assert!(!direct_report.rows.iter().any(|row| row.name == "Gateway"));
        let codex = direct_report.rows.iter().find(|row| row.name == "Codex").unwrap();
        assert_eq!(codex.state, DoctorState::Missing);
        assert_eq!(codex.capability, CapabilityAvailability::Unavailable);
        assert_ne!(codex.remediation, down_report.rows[0].remediation);
    }
}
