//! Bounded, read-only factory readiness report shared by CLI and MCP.
//!
//! The collector deliberately consumes existing typed evidence. It never
//! connects optional upstreams, launches a harness model turn, or spawns a
//! factory worker. Its only write is the credential-free Claude auth throttle
//! record shared with doctor (`~/.cas/cache/claude-auth`, cas-43b3).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::time::{Duration, Instant};

use cas_pty::{
    ConformanceStatus, Harness, HarnessConformanceReceipt, compare_version_to_pin,
    harness_conformance_receipts,
};
use serde::{Deserialize, Serialize};

use crate::bounded_process::{BoundedCommandError, Deadline, run_command};
use crate::cloud::{QueueHealth, SyncQueue};
use crate::config::Config;

pub use cas_repo_facts::preflight::{RepositoryFacts, RepositoryFailure, RepositoryProbe};

const SCHEMA_VERSION: u32 = 2;
const RUNTIME_BOUND: Duration = Duration::from_millis(6_500);
const COLLECTION_BUDGET: Duration = Duration::from_millis(6_000);
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const GIT_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const KNOWN_REPO_LIMIT: usize = 256;
const REQUIRED_CAS_TOOLS: [&str; 2] = ["coordination", "task"];

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PreflightOverall {
    Ready,
    Warn,
    Critical,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PreflightSeverity {
    Warning,
    Critical,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComponentState {
    Ready,
    Stale,
    Degraded,
    Missing,
    Critical,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProbeState {
    Observed,
    Unavailable,
    TimedOut,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct PreflightFinding {
    pub code: String,
    pub severity: PreflightSeverity,
    pub component: String,
    pub message: String,
    pub remediation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_evidence_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct BinaryPreflight {
    pub state: ComponentState,
    pub running_deployment_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configured_deployment_sha: Option<String>,
    pub build_date: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RepositoryPreflight {
    pub state: ComponentState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct CasMcpPreflight {
    pub state: ComponentState,
    pub cas_initialized: bool,
    pub configured: bool,
    pub observed_via_mcp: bool,
    pub registered_tools: Vec<String>,
    pub required_tools: Vec<String>,
    pub missing_required_tools: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct OptionalUpstreamPreflight {
    pub name: String,
    pub transport: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    pub attempts: u32,
    pub consecutive_failures: u32,
    pub tool_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_attempt_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_retry_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct OptionalUpstreamsPreflight {
    pub state: ComponentState,
    pub configured: usize,
    pub healthy: usize,
    pub degraded: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated_at_ms: Option<u64>,
    pub servers: Vec<OptionalUpstreamPreflight>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct HarnessPreflight {
    pub harness: String,
    pub required: bool,
    pub state: ComponentState,
    pub capability: cas_factory::CapabilityAvailability,
    pub capability_stale: bool,
    pub capability_observed_at_ms: Option<u64>,
    pub capability_expires_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validated_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_version: Option<String>,
    pub default_probe: ProbeState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_observed_default_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validated_at: Option<String>,
    pub evidence_refs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct FactoryPreflightReport {
    pub schema_version: u32,
    pub generated_at: String,
    pub overall: PreflightOverall,
    pub factory_blocked: bool,
    pub runtime_bound_ms: u64,
    pub runtime_elapsed_ms: u64,
    pub timed_out_components: Vec<String>,
    pub binary: BinaryPreflight,
    pub repository: RepositoryPreflight,
    pub cas_mcp: CasMcpPreflight,
    pub optional_upstreams: OptionalUpstreamsPreflight,
    pub harnesses: Vec<HarnessPreflight>,
    pub findings: Vec<PreflightFinding>,
}

#[derive(Debug, Clone)]
pub struct ProxySnapshotInput {
    pub generated_at_ms: u64,
    pub healthy: usize,
    pub degraded: usize,
    pub servers: Vec<OptionalUpstreamPreflight>,
}

#[cfg(feature = "mcp-proxy")]
impl From<cmcp_core::ProxyHealthSnapshot> for ProxySnapshotInput {
    fn from(snapshot: cmcp_core::ProxyHealthSnapshot) -> Self {
        let snapshot = snapshot.sanitized();
        Self {
            generated_at_ms: snapshot.generated_at_ms,
            healthy: snapshot.healthy,
            degraded: snapshot.degraded,
            servers: snapshot
                .servers
                .into_iter()
                .map(|server| OptionalUpstreamPreflight {
                    name: server.name,
                    transport: server.transport,
                    state: match server.state {
                        cmcp_core::UpstreamState::ExecutableMissing => {
                            "executable_missing".to_string()
                        }
                        state => format!("{:?}", state).to_ascii_lowercase(),
                    },
                    executable: server.executable,
                    attempts: server.attempts,
                    consecutive_failures: server.consecutive_failures,
                    tool_count: server.tool_count,
                    last_error_code: server.last_error_code,
                    last_error: server.last_error,
                    last_attempt_at_ms: server.last_attempt_at_ms,
                    next_retry_at_ms: server.next_retry_at_ms,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone)]
struct BinaryFacts {
    running_sha: String,
    source_sha: Option<String>,
    configured_sha: Option<String>,
    configured_sha_invalid: bool,
    source_probe_timed_out: bool,
    provenance: DeploymentProvenance,
    build_date: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeploymentRelation {
    Ahead,
    Behind,
    DivergedDocumentation,
    DivergedRuntime,
    Unavailable,
    TimedOut,
}

#[derive(Debug, Clone, Copy)]
struct DeploymentProvenance {
    relation: DeploymentRelation,
    released: bool,
}

impl Default for DeploymentProvenance {
    fn default() -> Self {
        Self {
            relation: DeploymentRelation::Unavailable,
            released: false,
        }
    }
}

#[derive(Debug, Clone)]
struct McpFacts {
    cas_initialized: bool,
    configured: bool,
    observed: bool,
    tools: Vec<String>,
}

#[derive(Debug, Clone)]
struct ProxyFacts {
    configured: usize,
    invalid_config: bool,
    snapshot: Option<ProxySnapshotInput>,
    evidence_failure: Option<ProxyEvidenceFailure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyEvidenceFailure {
    #[cfg(feature = "mcp-proxy")]
    ConfigInvalid,
    Missing,
    Invalid,
    Stale,
    Unavailable,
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
    fn covers(&self, harness: Harness) -> bool {
        let clients = match self {
            Self::Off => return false,
            Self::Ready { clients, .. } | Self::Unavailable { clients, .. } => clients,
        };
        let names: &[&str] = match harness {
            Harness::ClaudeCode => &["claude"],
            Harness::CodexCli => &["codex"],
            Harness::AntigravityCli => &["agy", "antigravity"],
            Harness::GrokBuild => &["grok", "xai"],
            Harness::OpenCode => return false,
        };
        clients.as_ref().is_none_or(|configured| {
            configured
                .iter()
                .any(|item| names.iter().any(|name| item.trim().eq_ignore_ascii_case(name)))
        })
    }
}

fn resolve_gateway_readiness(cas_root: &Path) -> GatewayReadiness {
    let settings = cas_mux::gateway::effective_settings(cas_root);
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
        Err(reason) => {
            let sanitized = dirs::home_dir()
                .map(|home| reason.replace(&home.display().to_string(), "~"))
                .unwrap_or(reason);
            GatewayReadiness::Unavailable {
                reason: sanitized,
                host,
                clients: settings.clients,
            }
        }
    }
}

#[derive(Debug, Clone)]
struct PreflightFacts {
    binary: BinaryFacts,
    repository: Result<RepositoryFacts, RepositoryFailure>,
    mcp: McpFacts,
    proxy: ProxyFacts,
    gateway: GatewayReadiness,
    receipts: Vec<HarnessConformanceReceipt>,
    default_versions: HashMap<Harness, VersionProbe>,
    required_harnesses: HashSet<Harness>,
    capability_snapshot: cas_factory::CapabilitySnapshot,
    cloud_queue: CloudQueueFacts,
    disk_percent: Option<u8>,
    last_sweep: Option<crate::artifacts::retention::host::SweepReport>,
    runtime_elapsed_ms: u64,
}

#[derive(Debug, Clone)]
struct CloudQueueFacts {
    held_personal: usize,
    team_only: bool,
    health: Option<QueueHealth>,
    pending_warning: usize,
    oldest_warning_secs: u64,
}

/// The binary observation already collected by doctor/preflight. Keeping it
/// separate from auth evidence lets a timeout remain Unknown rather than
/// being collapsed into a misleading missing-account result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinaryObservation {
    Observed(String),
    Unavailable,
    TimedOut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VersionProbe {
    Observed(String),
    Unavailable,
    TimedOut,
}

/// Provider endpoints the built-in harness routes key their identity on.
pub const CLAUDE_ENDPOINT: &str = "https://api.anthropic.com";
pub const CODEX_ENDPOINT: &str = "https://api.openai.com";
pub const GROK_ENDPOINT: &str = "https://api.x.ai";
pub const ANTIGRAVITY_ENDPOINT: &str = "https://cloudcode-pa.googleapis.com";

/// QwenCloud Token Plan's OpenAI-compatible endpoint.
pub const QWENCLOUD_TOKEN_PLAN_ENDPOINT: &str =
    "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1";

/// Canonical OpenCode provider id for the operator's Token Plan route.
pub const QWENCLOUD_TOKEN_PLAN_PROVIDER: &str = "qwencloud";

/// Build the route key used by all provider adapters. `account_profile` is a
/// label/path only; credentials and key values never enter the identity.
pub fn route_identity(
    harness: Harness,
    provider: &str,
    endpoint: &str,
    model: &str,
    account_profile: &str,
) -> cas_factory::RouteIdentity {
    cas_factory::RouteIdentity::new(
        harness_name(harness),
        provider,
        endpoint,
        model,
        account_profile,
    )
}

fn opencode_serving_identities() -> &'static [cas_pty::ServingIdentity] {
    static RECEIPTED: std::sync::OnceLock<Vec<cas_pty::ServingIdentity>> = std::sync::OnceLock::new();
    RECEIPTED.get_or_init(|| {
        harness_conformance_receipts().unwrap_or_default().into_iter()
            .filter(|receipt| receipt.harness == Harness::OpenCode && receipt.validates_pin())
            .filter_map(|receipt| receipt.serving_identity)
            .collect()
    })
}

/// The readiness route for every model OpenCode finds loaded on this machine.
/// Which those are changes while Cassy runs, so the route names none.
pub const OPENCODE_LOCAL_ROUTE: &str = "local";

/// The representative route for readiness checks. OpenCode's is this machine;
/// doctor checks its default, the hosted one, in a row of its own.
pub fn harness_probe_model(harness: Harness) -> String {
    if harness == Harness::OpenCode {
        return OPENCODE_LOCAL_ROUTE.to_owned();
    }
    cas_factory::default_worker_model_for_cli(supervisor_harness(harness)).to_owned()
}

/// Build the canonical identity for one built-in harness route. Callers that
/// display or consume evidence should use this exact key rather than matching
/// on the harness name alone: model, endpoint, and account profile are route
/// selectors too.
pub fn harness_route_identity(
    harness: Harness,
    model: &str,
    account_profile: &str,
) -> cas_factory::RouteIdentity {
    if harness == Harness::OpenCode && model == OPENCODE_LOCAL_ROUTE {
        return route_identity(harness, OPENCODE_LOCAL_ROUTE, "this machine", model, account_profile);
    }
    if harness == Harness::OpenCode
        && let Some(identity) = opencode_serving_identities().iter().find(|identity| {
            model.split_once('/') == Some((identity.provider.as_str(), identity.model.as_str()))
        })
    {
        return route_identity(harness, &identity.provider, &identity.endpoint, &identity.model, account_profile);
    }
    let (provider, endpoint) = match harness {
        Harness::ClaudeCode => ("anthropic", CLAUDE_ENDPOINT),
        Harness::CodexCli => ("openai", CODEX_ENDPOINT),
        Harness::GrokBuild => ("xai", GROK_ENDPOINT),
        Harness::AntigravityCli => ("google", ANTIGRAVITY_ENDPOINT),
        Harness::OpenCode => (QWENCLOUD_TOKEN_PLAN_PROVIDER, QWENCLOUD_TOKEN_PLAN_ENDPOINT),
    };
    let model = if harness == Harness::OpenCode {
        model
            .strip_prefix("qwencloud/")
            .or_else(|| model.strip_prefix("hosted-token-plan/"))
            .unwrap_or(model)
    } else {
        model
    };
    route_identity(harness, provider, endpoint, model, account_profile)
}

pub struct Application;

pub trait FactoryPreflightHooks {
    fn repo_probe(
        &self,
        deadline: Deadline,
        timeout: Duration,
        limit: usize,
    ) -> impl RepositoryProbe;
    fn compiled_cas_tool_names(&self) -> Vec<String>;
    #[cfg(feature = "mcp-proxy")]
    fn proxy_snapshot(&self, cas_root: &Path) -> Result<ProxySnapshotInput, ProxyEvidenceFailure>;
}

impl FactoryPreflightHooks for Application {
    fn repo_probe(
        &self,
        deadline: Deadline,
        timeout: Duration,
        limit: usize,
    ) -> impl RepositoryProbe {
        cas_repo_facts::repo_context::BoundedRepoProbe::new(deadline, timeout, limit)
    }

    fn compiled_cas_tool_names(&self) -> Vec<String> {
        crate::host::host().compiled_cas_tool_names()
    }

    #[cfg(feature = "mcp-proxy")]
    fn proxy_snapshot(&self, cas_root: &Path) -> Result<ProxySnapshotInput, ProxyEvidenceFailure> {
        crate::host::host().proxy_snapshot(cas_root)
    }
}

/// Collect one bounded report. `live_proxy` must be an already-collected
/// in-memory snapshot; this function never connects an upstream.
pub fn collect_factory_preflight(
    invocation_root: &Path,
    cas_root: &Path,
    observed_via_mcp: bool,
    live_proxy: Option<ProxySnapshotInput>,
) -> FactoryPreflightReport {
    collect_factory_preflight_with_hooks(
        invocation_root,
        cas_root,
        observed_via_mcp,
        live_proxy,
        &Application,
    )
}

pub fn collect_factory_preflight_with_hooks(
    invocation_root: &Path,
    cas_root: &Path,
    observed_via_mcp: bool,
    live_proxy: Option<ProxySnapshotInput>,
    hooks: &impl FactoryPreflightHooks,
) -> FactoryPreflightReport {
    let started = Instant::now();
    let deadline = Deadline::after(COLLECTION_BUDGET);
    // `cas_root` is resolved by the CLI/MCP boundary and is authoritative for
    // project-scoped evidence. `invocation_root` remains separate only for the
    // repo-binding check, so an explicit --cas-root for another checkout fails
    // closed instead of normalizing the mismatch away.
    let project_root = cas_root.parent().unwrap_or(invocation_root);
    let repo_probe = hooks.repo_probe(deadline, GIT_PROBE_TIMEOUT, KNOWN_REPO_LIMIT);
    let default_versions = probe_default_harness_versions(deadline);
    let receipts = harness_conformance_receipts().unwrap_or_default();
    let gateway = resolve_gateway_readiness(cas_root);
    let capability_snapshot =
        collect_capability_snapshot_with_gateway(&default_versions, &receipts, deadline, &gateway);
    let facts = PreflightFacts {
        binary: collect_binary_facts(project_root, &repo_probe, deadline),
        repository: repo_probe.collect_repository_facts(invocation_root, cas_root),
        mcp: McpFacts {
            cas_initialized: cas_root.is_dir(),
            configured: cas_mcp_is_configured(project_root),
            observed: observed_via_mcp,
            tools: hooks.compiled_cas_tool_names(),
        },
        proxy: collect_proxy_facts(cas_root, live_proxy, hooks),
        gateway,
        capability_snapshot,
        receipts,
        default_versions,
        required_harnesses: required_harnesses(project_root),
        cloud_queue: collect_cloud_queue_facts(cas_root),
        disk_percent: crate::artifacts::retention::host::disk_percent(cas_root)
            .into_iter().chain(crate::artifacts::retention::host::disk_percent(&crate::store::known_repos::host_cas_dir())).max(),
        last_sweep: crate::artifacts::retention::host::last_report(),
        runtime_elapsed_ms: started.elapsed().as_millis() as u64,
    };
    build_report(facts)
}

fn build_report(facts: PreflightFacts) -> FactoryPreflightReport {
    let mut findings = Vec::new();
    let mut timed_out_components = Vec::new();
    if facts.binary.source_probe_timed_out {
        timed_out_components.push("binary.source".to_string());
    }
    if facts.binary.provenance.relation == DeploymentRelation::TimedOut {
        timed_out_components.push("binary.provenance".to_string());
    }
    if matches!(&facts.repository, Err(RepositoryFailure::TimedOut)) {
        timed_out_components.push("repository".to_string());
    }
    timed_out_components.extend(
        facts
            .default_versions
            .iter()
            .filter_map(|(harness, probe)| {
                matches!(probe, VersionProbe::TimedOut)
                    .then(|| format!("harness.{}", harness_name(*harness)))
            }),
    );
    timed_out_components.sort();
    let binary = classify_binary(facts.binary, &mut findings);
    let repository = classify_repository(facts.repository, &mut findings);
    let cas_mcp = classify_mcp(facts.mcp, &mut findings);
    let optional_upstreams = classify_proxy(facts.proxy, &mut findings);
    classify_cloud_queue(facts.cloud_queue, &mut findings);
    classify_disk_pressure(facts.disk_percent, facts.last_sweep.as_ref(), &mut findings);
    classify_gateway(&facts.gateway, &mut findings);
    let harnesses = classify_harnesses(
        facts.receipts,
        facts.default_versions,
        &facts.required_harnesses,
        &facts.capability_snapshot,
        &facts.gateway,
        &mut findings,
    );

    let factory_blocked = findings
        .iter()
        .any(|finding| finding.severity == PreflightSeverity::Critical);
    let overall = if factory_blocked {
        PreflightOverall::Critical
    } else if findings.is_empty() {
        PreflightOverall::Ready
    } else {
        PreflightOverall::Warn
    };

    FactoryPreflightReport {
        schema_version: SCHEMA_VERSION,
        generated_at: chrono::Utc::now().to_rfc3339(),
        overall,
        factory_blocked,
        runtime_bound_ms: RUNTIME_BOUND.as_millis() as u64,
        runtime_elapsed_ms: facts.runtime_elapsed_ms,
        timed_out_components,
        binary,
        repository,
        cas_mcp,
        optional_upstreams,
        harnesses,
        findings,
    }
}

/// Read persisted queue evidence without creating a database or reaching the
/// cloud. Preflight remains a bounded, read-only local diagnostic.
fn classify_disk_pressure(percent: Option<u8>, last: Option<&crate::artifacts::retention::host::SweepReport>, findings: &mut Vec<PreflightFinding>) {
    if let Some(percent) = percent.filter(|percent| *percent > crate::artifacts::retention::host::PRESSURE_PERCENT) {
        let evidence = last.map(|report| {
            let preserved = report.rows.iter().filter(|row| row.disposition.starts_with("retained:") || row.disposition.starts_with("pending"))
                .take(5).map(|row| format!("{}: {}", row.path.display(), row.disposition)).collect::<Vec<_>>().join("; ");
            format!("last sweep at {} reclaimed_bytes={} incomplete={}; preserved: {}; errors: {}",
                report.at, report.reclaimed_bytes(), report.incomplete, preserved, report.errors.join("; "))
        }).unwrap_or_else(|| "No completed host sweep recorded".into());
        findings.push(PreflightFinding {
            code: "disk.pressure".into(), severity: PreflightSeverity::Warning,
            component: "disk".into(),
            message: format!("Disk usage {percent}% exceeds 80%; {evidence}"),
            remediation: "Run cas factory gc cleanup; inspect retained paths before reclaiming additional space".into(),
            last_evidence_at: last.and_then(|report| chrono::DateTime::from_timestamp(report.at, 0)).map(|at| at.to_rfc3339()),
        });
    }
}

fn collect_cloud_queue_facts(cas_root: &Path) -> CloudQueueFacts {
    let cloud = Config::load(cas_root)
        .unwrap_or_default()
        .cloud
        .unwrap_or_default();
    let health = if cas_root.join("cas.db").is_file() {
        SyncQueue::open_read_only(cas_root)
            .and_then(|queue| queue.health(cloud.max_retries.max(1), chrono::Utc::now()))
            .ok()
    } else {
        None
    };
    let linked = crate::cloud::CloudConfig::load_from_cas_dir(cas_root).ok();
    let held_personal = linked
        .as_ref()
        .and_then(|config| config.active_team_id())
        .and_then(|team| {
            let project = crate::cloud::resolve_canonical_id_for_sync(cas_root).ok()?;
            let queue = SyncQueue::open_read_only(cas_root).ok()?;
            queue.migratable_personal_row_count(&team, &project).ok()
        })
        .unwrap_or(0);
    CloudQueueFacts {
        held_personal,
        team_only: linked.is_some_and(|c| c.team_only),
        health,
        pending_warning: cloud.queue_pending_warning.max(1),
        oldest_warning_secs: cloud.queue_oldest_warning_secs.max(1),
    }
}

fn classify_cloud_queue(facts: CloudQueueFacts, findings: &mut Vec<PreflightFinding>) {
    if facts.held_personal > 0 {
        findings.push(warning("cloud.personal_queue_held", "cloud_queue",
            &format!("{} personal row(s) held: team-linked sync drains only the team queue; cloud.team_only is {}.", facts.held_personal, if facts.team_only {"on"} else {"off"}),
            SyncQueue::personal_backlog_remedy(facts.team_only), None));
    }
    let Some(health) = facts.health else {
        return;
    };
    let pending_wedged = health.pending >= facts.pending_warning;
    let age_wedged = health
        .oldest_age_secs
        .is_some_and(|age| age >= facts.oldest_warning_secs as i64);
    if !pending_wedged && !age_wedged && health.unreviewed_conflicts == 0 {
        return;
    }

    let oldest = health
        .oldest_age_secs
        .map(format_queue_age)
        .unwrap_or_else(|| "none".to_string());
    let last_error = health.last_error.as_deref().unwrap_or("none recorded");
    let message = format!(
        "Cloud sync queue warning: {} pending; oldest pending age {}; last push error: {}; retained conflict snapshots: {}.",
        health.pending, oldest, last_error, health.unreviewed_conflicts
    );
    findings.push(warning(
        "cloud.queue_unhealthy",
        "cloud_queue",
        &message,
        "Check `cas cloud queue` and the daemon logs; pending sync is a warning and does not block factory launch.",
        health.oldest_item.map(|at| at.to_rfc3339()),
    ));
}

fn format_queue_age(age_secs: i64) -> String {
    if age_secs >= 3600 {
        format!("{}h {}m", age_secs / 3600, (age_secs % 3600) / 60)
    } else if age_secs >= 60 {
        format!("{}m", age_secs / 60)
    } else {
        format!("{}s", age_secs)
    }
}

fn classify_binary(facts: BinaryFacts, findings: &mut Vec<PreflightFinding>) -> BinaryPreflight {
    let running_clean = facts.running_sha.trim_end_matches("-dirty");
    let dirty = facts.running_sha.ends_with("-dirty");
    let expected = facts
        .configured_sha
        .as_deref()
        .or(facts.source_sha.as_deref());
    let matches = expected.is_some_and(|sha| shas_compatible(sha, running_clean));

    let (state, remediation) = if facts.configured_sha_invalid {
        let remediation =
            "Set CAS_EXPECTED_DEPLOYMENT_SHA to a 7-40 character hexadecimal commit SHA."
                .to_string();
        findings.push(warning(
            "binary.expected_sha_invalid",
            "binary",
            "Configured Cassy deployment SHA is invalid.",
            &remediation,
            None,
        ));
        (ComponentState::Stale, Some(remediation))
    } else if running_clean == "unknown" || dirty {
        let remediation =
            "Rebuild Cassy from a clean source checkout and restart `cas serve`.".to_string();
        findings.push(warning(
            "binary.identity_untrusted",
            "binary",
            "Running Cassy binary identity is unknown or dirty.",
            &remediation,
            None,
        ));
        (ComponentState::Stale, Some(remediation))
    } else if facts.source_probe_timed_out && expected.is_none() {
        let remediation =
            "Retry preflight after local Git is responsive, or set CAS_EXPECTED_DEPLOYMENT_SHA."
                .to_string();
        findings.push(warning(
            "binary.source_probe_timed_out",
            "binary",
            "Cassy source identity did not complete within the shared preflight deadline.",
            &remediation,
            None,
        ));
        (ComponentState::Stale, Some(remediation))
    } else if expected.is_none() {
        let remediation = "Run preflight from the Cassy source checkout, set CAS_SOURCE_DIR, or set CAS_EXPECTED_DEPLOYMENT_SHA."
            .to_string();
        findings.push(warning(
            "binary.source_evidence_missing",
            "binary",
            "No Cassy source or configured deployment SHA is available for comparison.",
            &remediation,
            None,
        ));
        (ComponentState::Stale, Some(remediation))
    } else if !matches && facts.configured_sha.is_some() {
        let remediation =
            "Deploy the configured CAS_EXPECTED_DEPLOYMENT_SHA and reconnect MCP; the explicit deployment pin takes precedence over checkout history.".to_string();
        findings.push(warning(
            "binary.deployment_stale",
            "binary",
            "Running Cassy binary SHA differs from the explicitly configured deployment SHA.",
            &remediation,
            None,
        ));
        (ComponentState::Stale, Some(remediation))
    } else if !matches {
        let (code, message, remediation, state) = match facts.provenance.relation {
            DeploymentRelation::Ahead => (
                "binary.checkout_behind",
                "Running Cassy contains the source checkout commit; the checkout is older than the runtime.",
                "Use a checkout matching the running deployment for source work; no runtime rebuild or downgrade is needed.",
                ComponentState::Ready,
            ),
            DeploymentRelation::DivergedDocumentation if facts.provenance.released => (
                "binary.checkout_diverged",
                "Running Cassy matches its release tag; the checkout diverges only in documentation absent from that runtime.",
                "Use the release checkout for source work, or retain this documentation checkout; no runtime rebuild or downgrade is needed.",
                ComponentState::Ready,
            ),
            DeploymentRelation::Behind => (
                "binary.deployment_stale",
                "Running Cassy is an ancestor of the source checkout and may lack required deployment changes.",
                "Deploy the intended clean source commit and reconnect MCP.",
                ComponentState::Stale,
            ),
            DeploymentRelation::DivergedDocumentation | DeploymentRelation::DivergedRuntime => (
                "binary.deployment_diverged",
                "Running Cassy and the source checkout diverge; required runtime compatibility is not established.",
                "Select the intended deployment with CAS_EXPECTED_DEPLOYMENT_SHA or deploy a clean runtime containing the required source changes; do not infer a downgrade from a different SHA alone.",
                ComponentState::Stale,
            ),
            DeploymentRelation::Unavailable | DeploymentRelation::TimedOut => (
                "binary.deployment_unverified",
                "Local Git evidence could not establish the running deployment's relationship to the source checkout.",
                "Retry preflight with complete, responsive local Git history, or set CAS_EXPECTED_DEPLOYMENT_SHA before deciding whether to replace the runtime.",
                ComponentState::Stale,
            ),
        };
        findings.push(warning(code, "binary", message, remediation, None));
        (state, Some(remediation.to_string()))
    } else {
        (ComponentState::Ready, None)
    };

    BinaryPreflight {
        state,
        running_deployment_sha: facts.running_sha,
        source_sha: facts.source_sha,
        configured_deployment_sha: facts.configured_sha,
        build_date: facts.build_date,
        remediation,
    }
}

fn shas_compatible(left: &str, right: &str) -> bool {
    valid_sha(left) && valid_sha(right) && (left.starts_with(right) || right.starts_with(left))
}

pub fn classify_repository(
    facts: Result<RepositoryFacts, RepositoryFailure>,
    findings: &mut Vec<PreflightFinding>,
) -> RepositoryPreflight {
    match facts {
        Ok(facts) => RepositoryPreflight {
            state: ComponentState::Ready,
            selector: Some(facts.selector),
            target_branch: Some(facts.target_branch),
            remediation: None,
        },
        Err(reason) => {
            let (code, message, remediation) = match reason {
                RepositoryFailure::Missing(input) => (
                    "repository.unresolved",
                    input,
                    "Run from the intended initialized Git checkout and ensure it has a canonical project ID or origin remote.",
                ),
                RepositoryFailure::Wrong => (
                    "repository.wrong",
                    "The active checkout and resolved Cassy project identify different repositories.",
                    "Change to the intended project checkout and rerun preflight before spawning workers.",
                ),
                RepositoryFailure::Ambiguous => (
                    "repository.ambiguous",
                    "The canonical repository selector matches multiple host checkouts.",
                    "Run `cas known-repos status`, then `cas known-repos bind --repo <path>` to make an explicit host-local choice.",
                ),
                RepositoryFailure::StaleBinding => (
                    "repository.binding_stale",
                    "The explicit host-local repository binding no longer matches live Git identity.",
                    "Run `cas known-repos status`, explicitly unbind the stale selector, then bind the intended canonical repository root.",
                ),
                RepositoryFailure::TimedOut => (
                    "repository.probe_timed_out",
                    "Repository identity did not complete within the shared preflight deadline.",
                    "Make local Git and the host known-repo registry responsive, then rerun preflight.",
                ),
                RepositoryFailure::CandidateLimit => (
                    "repository.candidate_limit",
                    "The host known-repo registry exceeds the bounded preflight candidate limit.",
                    "Run `cas known-repos prune-missing --dry-run`, then `cas known-repos prune-missing`; rerun preflight afterward.",
                ),
            };
            findings.push(critical(code, "repository", message, remediation, None));
            RepositoryPreflight {
                state: ComponentState::Critical,
                selector: None,
                target_branch: None,
                remediation: Some(remediation.to_string()),
            }
        }
    }
}

fn classify_mcp(facts: McpFacts, findings: &mut Vec<PreflightFinding>) -> CasMcpPreflight {
    let missing: Vec<String> = REQUIRED_CAS_TOOLS
        .iter()
        .filter(|required| !facts.tools.iter().any(|tool| tool == **required))
        .map(|tool| (*tool).to_string())
        .collect();
    let available =
        facts.cas_initialized && (facts.observed || facts.configured) && missing.is_empty();
    let remediation = if available {
        None
    } else if !facts.cas_initialized {
        Some("Run `cas init` in the intended project, then rerun preflight.".to_string())
    } else if !missing.is_empty() {
        Some(
            "Rebuild/reinstall Cassy with the complete MCP tool registry, then restart `cas serve`."
                .to_string(),
        )
    } else {
        Some("Run `cas init` to register `{ \"command\": \"cas\", \"args\": [\"serve\"] }`, then restart the harness.".to_string())
    };
    if !available {
        findings.push(critical(
            if !facts.cas_initialized {
                "cas_mcp.cas_not_initialized"
            } else if missing.is_empty() {
                "cas_mcp.registration_missing"
            } else {
                "cas_mcp.required_tools_missing"
            },
            "cas_mcp",
            if !facts.cas_initialized {
                "Cassy is not initialized in the resolved project."
            } else if missing.is_empty() {
                "CAS MCP is neither live-observed nor correctly registered."
            } else {
                "The compiled CAS MCP registry is missing required coordination/task tools."
            },
            remediation.as_deref().unwrap_or_default(),
            None,
        ));
    }
    CasMcpPreflight {
        state: if available {
            ComponentState::Ready
        } else {
            ComponentState::Critical
        },
        cas_initialized: facts.cas_initialized,
        configured: facts.configured,
        observed_via_mcp: facts.observed,
        registered_tools: facts.tools,
        required_tools: REQUIRED_CAS_TOOLS
            .iter()
            .map(|tool| (*tool).to_string())
            .collect(),
        missing_required_tools: missing,
        remediation,
    }
}

fn classify_proxy(
    facts: ProxyFacts,
    findings: &mut Vec<PreflightFinding>,
) -> OptionalUpstreamsPreflight {
    if facts.invalid_config {
        let remediation =
            "Repair `.cas/proxy.toml`, then restart `cas serve` to refresh optional upstream health."
                .to_string();
        findings.push(warning(
            "optional_upstreams.config_invalid",
            "optional_upstreams",
            "Optional upstream configuration is invalid.",
            &remediation,
            None,
        ));
        return OptionalUpstreamsPreflight {
            state: ComponentState::Degraded,
            configured: facts.configured,
            healthy: 0,
            degraded: facts.configured,
            generated_at_ms: None,
            servers: Vec::new(),
            remediation: Some(remediation),
        };
    }

    let Some(snapshot) = facts.snapshot else {
        let remediation =
            "Restart `cas serve` to regenerate credential-free optional-upstream health."
                .to_string();
        let (code, summary) = match facts.evidence_failure {
            Some(ProxyEvidenceFailure::Invalid) => (
                "optional_upstreams.health_invalid",
                "Optional upstream health evidence is invalid.",
            ),
            Some(ProxyEvidenceFailure::Stale) => (
                "optional_upstreams.health_stale",
                "Optional upstream health evidence does not match current configuration.",
            ),
            Some(ProxyEvidenceFailure::Unavailable) => (
                "optional_upstreams.startup_unavailable",
                "Optional upstream startup did not produce usable health evidence.",
            ),
            _ => (
                "optional_upstreams.health_missing",
                "Optional upstream health evidence is unavailable.",
            ),
        };
        findings.push(warning(
            code,
            "optional_upstreams",
            summary,
            &remediation,
            None,
        ));
        return OptionalUpstreamsPreflight {
            state: ComponentState::Degraded,
            configured: facts.configured,
            healthy: 0,
            degraded: facts.configured,
            generated_at_ms: None,
            servers: Vec::new(),
            remediation: Some(remediation),
        };
    };

    let degraded = snapshot.degraded > 0;
    let remediation = degraded.then(|| {
        "Inspect error codes/backoff due times and repair the optional upstream; factory launch may continue."
            .to_string()
    });
    if degraded {
        findings.push(warning(
            "optional_upstreams.degraded",
            "optional_upstreams",
            "One or more optional upstream MCP servers are degraded or backing off.",
            remediation.as_deref().unwrap_or_default(),
            Some(snapshot.generated_at_ms.to_string()),
        ));
    }
    OptionalUpstreamsPreflight {
        state: if degraded {
            ComponentState::Degraded
        } else {
            ComponentState::Ready
        },
        configured: facts.configured.max(snapshot.servers.len()),
        healthy: snapshot.healthy,
        degraded: snapshot.degraded,
        generated_at_ms: Some(snapshot.generated_at_ms),
        servers: snapshot.servers,
        remediation,
    }
}

fn registered_harnesses() -> Vec<Harness> {
    cas_factory::registered_harnesses()
        .expect("embedded lane registry must expose a valid harness catalog")
        .into_iter()
        .map(|harness| match harness {
            cas_mux::SupervisorCli::Claude => Harness::ClaudeCode,
            cas_mux::SupervisorCli::Codex => Harness::CodexCli,
            cas_mux::SupervisorCli::Grok => Harness::GrokBuild,
            cas_mux::SupervisorCli::OpenCode => Harness::OpenCode,
            cas_mux::SupervisorCli::Agy => Harness::AntigravityCli,
        })
        .collect()
}

fn supervisor_harness(harness: Harness) -> cas_mux::SupervisorCli {
    match harness {
        Harness::ClaudeCode => cas_mux::SupervisorCli::Claude,
        Harness::CodexCli => cas_mux::SupervisorCli::Codex,
        Harness::GrokBuild => cas_mux::SupervisorCli::Grok,
        Harness::OpenCode => cas_mux::SupervisorCli::OpenCode,
        Harness::AntigravityCli => cas_mux::SupervisorCli::Agy,
    }
}

fn account_dir_for_harness(harness: Harness) -> Option<String> {
    let variable = match harness {
        Harness::ClaudeCode => "CLAUDE_CONFIG_DIR",
        Harness::CodexCli => "CODEX_HOME",
        Harness::GrokBuild => "GROK_HOME",
        // agy keeps one signed-in account under ~/.gemini; no selector variable.
        Harness::OpenCode | Harness::AntigravityCli => return None,
    };
    std::env::var(variable)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn classify_gateway(gateway: &GatewayReadiness, findings: &mut Vec<PreflightFinding>) {
    if let GatewayReadiness::Unavailable { reason, host, .. } = gateway {
        let message = match host {
            Some(where_) => format!("Home Gateway unavailable ({where_}): {reason}"),
            None => format!("Home Gateway unavailable: {reason}"),
        };
        findings.push(critical(
            "gateway.unavailable",
            "gateway",
            &message,
            "Verify the Home Gateway service, endpoint, and key file, then rerun `cas factory preflight`.",
            None,
        ));
    }
}

fn collect_capability_snapshot_with_gateway(
    default_versions: &HashMap<Harness, VersionProbe>,
    receipts: &[HarnessConformanceReceipt],
    deadline: Deadline,
    gateway: &GatewayReadiness,
) -> cas_factory::CapabilitySnapshot {
    collect_capability_snapshot_with_gateway_and_probe(
        default_versions,
        receipts,
        deadline,
        &[],
        gateway,
        |harness, model, account_dir, binary, receipt, now_ms, deadline| {
            crate::host::host().probe_harness(
                harness,
                model,
                account_dir,
                binary,
                receipt,
                now_ms,
                deadline,
            )
        },
    )
}

fn collect_capability_snapshot_with_codex_accounts(
    default_versions: &HashMap<Harness, VersionProbe>,
    receipts: &[HarnessConformanceReceipt],
    deadline: Deadline,
    codex_accounts: &[String],
) -> cas_factory::CapabilitySnapshot {
    collect_capability_snapshot_with_gateway_and_probe(
        default_versions,
        receipts,
        deadline,
        codex_accounts,
        &GatewayReadiness::Off,
        |harness, model, account_dir, binary, receipt, now_ms, deadline| {
            crate::host::host().probe_harness(
                harness,
                model,
                account_dir,
                binary,
                receipt,
                now_ms,
                deadline,
            )
        },
    )
}

fn collect_capability_snapshot_with_gateway_and_probe<F>(
    default_versions: &HashMap<Harness, VersionProbe>,
    receipts: &[HarnessConformanceReceipt],
    deadline: Deadline,
    codex_accounts: &[String],
    gateway: &GatewayReadiness,
    probe: F,
) -> cas_factory::CapabilitySnapshot
where
    F: Fn(
            Harness,
            &str,
            Option<&str>,
            &BinaryObservation,
            Option<&HarnessConformanceReceipt>,
            u64,
            Deadline,
        ) -> (cas_factory::RouteIdentity, cas_factory::CapabilityEvidence)
        + Sync,
{
    let registry = cas_factory::registry()
        .expect("embedded lane registry must expose valid capability routes");
    let now_ms = cas_factory::CapabilitySnapshot::now_ms();
    let mut snapshot = cas_factory::CapabilitySnapshot::default();
    let mut jobs = Vec::new();
    for harness in registered_harnesses() {
        let binary = match default_versions.get(&harness) {
            Some(VersionProbe::Observed(version)) => BinaryObservation::Observed(version.clone()),
            Some(VersionProbe::TimedOut) => BinaryObservation::TimedOut,
            Some(VersionProbe::Unavailable) | None => BinaryObservation::Unavailable,
        };
        let mut account_dirs = vec![account_dir_for_harness(harness)];
        if harness == Harness::CodexCli {
            for account in codex_accounts {
                if !account_dirs.iter().any(|dir| dir.as_ref() == Some(account)) {
                    account_dirs.push(Some(account.clone()));
                }
            }
        }
        let mut models = vec![harness_probe_model(harness)];
        for recipe in registry.recipes.values() {
            if recipe.harness == supervisor_harness(harness)
                && !models.iter().any(|model| model == &recipe.model)
            {
                models.push(recipe.model.clone());
            }
        }
        if gateway.covers(harness) && matches!(binary, BinaryObservation::Observed(_)) {
            for account_dir in &account_dirs {
                let profile = account_dir.as_deref().unwrap_or("default");
                for model in &models {
                    let identity = harness_route_identity(harness, model, profile);
                    let evidence = match gateway {
                        GatewayReadiness::Ready { .. } => cas_factory::CapabilityEvidence::new(
                            cas_factory::CapabilityAvailability::Available,
                            now_ms,
                        )
                        .with_reason("Home Gateway ready (local OAuth login not required)"),
                        GatewayReadiness::Unavailable { reason, .. } => {
                            cas_factory::CapabilityEvidence::new(
                                cas_factory::CapabilityAvailability::Unavailable,
                                now_ms,
                            )
                            .with_reason(format!("Home Gateway unavailable: {reason}"))
                            .with_remediation(
                                "Verify the Home Gateway service, endpoint, and key file, then rerun `cas factory preflight`.",
                            )
                        }
                        GatewayReadiness::Off => unreachable!(),
                    };
                    snapshot.record(identity, evidence);
                }
            }
            continue;
        }
        let receipt = receipts
            .iter()
            .find(|receipt| receipt.harness == harness)
            .cloned();
        for account_dir in account_dirs {
            for model in &models {
                jobs.push((
                    harness,
                    model.clone(),
                    account_dir.clone(),
                    binary.clone(),
                    receipt.clone(),
                ));
            }
        }
    }

    let probe = &probe;
    std::thread::scope(|scope| {
        let handles = jobs
            .into_iter()
            .map(|(harness, model, account_dir, binary, receipt)| {
                scope.spawn(move || {
                    probe(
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
            // Start every bounded probe before joining: a slow/default
            // account must not consume the shared budget before a usable one.
            .collect::<Vec<_>>();
        for handle in handles {
            if let Ok((identity, evidence)) = handle.join() {
                snapshot.record(identity, evidence);
            }
        }
    });
    snapshot
}

/// Collect the current capability evidence used by an explicit lane spawn.
///
/// This is intentionally separate from session startup: lane selection is an
/// explicit factory operation, so it may use the same bounded provider probes
/// as `cas factory doctor`/`preflight` without turning ordinary MCP startup
/// into a network or credential probe.
pub fn collect_live_capability_snapshot() -> cas_factory::CapabilitySnapshot {
    let deadline = Deadline::after(COLLECTION_BUDGET);
    let default_versions = probe_default_harness_versions(deadline);
    let receipts = harness_conformance_receipts().unwrap_or_default();
    // A selected requester account retains priority. Only an unscoped lane
    // asks whether a recipe can run on any registered account.
    // Keep each observation keyed by its real CODEX_HOME; doctor/preflight
    // still describe only their specifically selected account.
    let codex_accounts = account_dir_for_harness(Harness::CodexCli)
        .is_none()
        .then(dirs::home_dir)
        .flatten()
        .map(|home| crate::host::host().codex_account_dirs(&home))
        .unwrap_or_default();
    collect_capability_snapshot_with_codex_accounts(
        &default_versions,
        &receipts,
        deadline,
        &codex_accounts,
    )
}
fn classify_harnesses(
    receipts: Vec<HarnessConformanceReceipt>,
    default_versions: HashMap<Harness, VersionProbe>,
    required_harnesses: &HashSet<Harness>,
    capability_snapshot: &cas_factory::CapabilitySnapshot,
    gateway: &GatewayReadiness,
    findings: &mut Vec<PreflightFinding>,
) -> Vec<HarnessPreflight> {
    registered_harnesses()
        .into_iter()
        .map(|harness| {
            let receipt = receipts.iter().find(|receipt| receipt.harness == harness);
            let required = required_harnesses.contains(&harness);
            let probe = default_versions
                .get(&harness)
                .cloned()
                .unwrap_or(VersionProbe::Unavailable);
            let (default_version, default_probe) = match probe {
                VersionProbe::Observed(version) => (Some(version), ProbeState::Observed),
                VersionProbe::Unavailable => (None, ProbeState::Unavailable),
                VersionProbe::TimedOut => (None, ProbeState::TimedOut),
            };
            let harness_name = harness_name(harness).to_string();
            let model = harness_probe_model(harness);
            let account_profile = account_dir_for_harness(harness).unwrap_or_else(|| "default".into());
            let identity = harness_route_identity(harness, &model, &account_profile);
            let capability_status = capability_snapshot.status_at(
                &identity,
                cas_factory::CapabilitySnapshot::now_ms(),
            );
            let capability = capability_status
                .as_ref()
                .map_or(cas_factory::CapabilityAvailability::Unknown, |status| {
                    status.availability
                });
            let capability_stale = capability_status.as_ref().is_some_and(|status| status.stale);
            let capability_observed_at_ms = capability_status
                .as_ref()
                .map(|status| status.observed_at_ms);
            let capability_expires_at_ms = capability_status
                .as_ref()
                .map(|status| status.expires_at_ms);
            let Some(receipt) = receipt else {
                let remediation = format!(
                    "Run and persist the typed {harness_name} factory conformance matrix."
                );
                if required {
                    findings.push(warning(
                        "harness.receipt_missing",
                        &format!("harness.{harness_name}"),
                        &format!(
                            "Required {harness_name} has no typed conformance receipt."
                        ),
                        &remediation,
                        None,
                    ));
                }
                return HarnessPreflight {
                    harness: harness_name,
                    required,
                    state: ComponentState::Missing,
                    capability,
                    capability_stale,
                    capability_observed_at_ms,
                    capability_expires_at_ms,
                    validated_version: None,
                    default_version,
                    default_probe,
                    receipt_observed_default_version: None,
                    receipt_id: None,
                    receipt_result: None,
                    validated_at: None,
                    evidence_refs: Vec::new(),
                    remediation: Some(remediation),
                };
            };

            let validates = receipt.validates_pin();
            let below_claude_floor = harness == Harness::ClaudeCode
                && default_version.as_deref().is_some_and(|installed| {
                    compare_version_to_pin(installed, &receipt.harness_version)
                        == Some(std::cmp::Ordering::Less)
                });
            let drift = default_version
                .as_ref()
                .is_some_and(|default| default != &receipt.harness_version);
            let default_missing = default_version.is_none();
            let mut state = ComponentState::Ready;
            let mut remediation = None;
            if !validates {
                state = ComponentState::Stale;
                let action = format!(
                    "Repair failed required checks and rerun the typed {harness_name} conformance matrix."
                );
                if required {
                    findings.push(warning(
                        "harness.validation_failed",
                        &format!("harness.{harness_name}"),
                        &format!("{harness_name} receipt does not pass every required check."),
                        &action,
                        Some(receipt.validated_at.clone()),
                    ));
                }
                remediation = Some(action);
            } else if below_claude_floor {
                state = ComponentState::Stale;
                let installed = default_version.as_deref().unwrap_or("unavailable");
                let action = format!(
                    "Run `claude update` to reach Claude Code {} or newer, then rerun `cas factory preflight`.",
                    receipt.harness_version
                );
                if required {
                    findings.push(warning(
                        "harness.claude_below_validated",
                        &format!("harness.{harness_name}"),
                        &format!(
                            "Claude Code installed version {installed} is below validated version {}.",
                            receipt.harness_version
                        ),
                        &action,
                        Some(receipt.validated_at.clone()),
                    ));
                }
                remediation = Some(action);
            } else if drift {
                state = ComponentState::Stale;
                // A newer default is usable drift (capability stays Available);
                // only an older one is told to move back to the validated version.
                let newer = default_version.as_deref().is_some_and(|installed| {
                    compare_version_to_pin(installed, &receipt.harness_version)
                        == Some(std::cmp::Ordering::Greater)
                });
                let action = if newer {
                    format!(
                        "The newer {harness_name} default is usable; rerun the typed {harness_name} conformance matrix to renew the receipt."
                    )
                } else {
                    format!(
                        "Use validated {harness_name} {} or rerun the full matrix for the current default before updating the pin.",
                        receipt.harness_version
                    )
                };
                if required {
                    findings.push(warning(
                        "harness.version_drift",
                        &format!("harness.{harness_name}"),
                        &format!(
                            "{harness_name} default version differs from validated version {}.",
                            receipt.harness_version
                        ),
                        &action,
                        Some(receipt.validated_at.clone()),
                    ));
                }
                remediation = Some(action);
            } else if default_missing {
                state = ComponentState::Stale;
                let action =
                    format!("Install {harness_name} or make its default binary available on PATH.");
                if required {
                    findings.push(warning(
                        "harness.default_unavailable",
                        &format!("harness.{harness_name}"),
                        &format!("{harness_name} default version could not be observed."),
                        &action,
                        Some(receipt.validated_at.clone()),
                    ));
                }
                remediation = Some(action);
            }

            if capability != cas_factory::CapabilityAvailability::Available {
                let gateway_down_for_harness =
                    matches!(gateway, GatewayReadiness::Unavailable { .. })
                        && gateway.covers(harness);
                let action = capability_status
                    .as_ref()
                    .and_then(|status| status.remediation.clone())
                    .unwrap_or_else(|| {
                        "Rerun `cas factory doctor` to refresh route capability evidence."
                            .to_string()
                    });
                if required && !gateway_down_for_harness {
                    findings.push(warning(
                        "harness.capability_unavailable",
                        &format!("harness.{harness_name}"),
                        &format!(
                            "{harness_name} capability is {:?}{}.",
                            capability,
                            capability_stale.then_some(" (evidence is stale)").unwrap_or_default()
                        ),
                        &action,
                        capability_observed_at_ms.and_then(|timestamp| {
                            chrono::DateTime::from_timestamp_millis(timestamp as i64)
                                .map(|time| time.to_rfc3339())
                        }),
                    ));
                }
                if state == ComponentState::Ready {
                    state = if capability == cas_factory::CapabilityAvailability::Unavailable {
                        ComponentState::Missing
                    } else {
                        ComponentState::Stale
                    };
                }
                if remediation.is_none() {
                    remediation = Some(action);
                }
            }

            HarnessPreflight {
                harness: harness_name,
                required,
                state,
                capability,
                capability_stale,
                capability_observed_at_ms,
                capability_expires_at_ms,
                validated_version: Some(receipt.harness_version.clone()),
                default_version,
                default_probe,
                receipt_observed_default_version: receipt
                    .observed_default_harness_version
                    .clone(),
                receipt_id: Some(receipt.receipt_id.clone()),
                receipt_result: Some(match receipt.result {
                    ConformanceStatus::Pass => "pass",
                    ConformanceStatus::Fail => "fail",
                    ConformanceStatus::NotCovered => "not_covered",
                }
                .to_string()),
                validated_at: Some(receipt.validated_at.clone()),
                evidence_refs: receipt
                    .evidence
                    .iter()
                    .map(|evidence| evidence.reference.clone())
                    .collect(),
                remediation,
            }
        })
        .collect()
}

fn warning(
    code: &str,
    component: &str,
    message: &str,
    remediation: &str,
    last_evidence_at: Option<String>,
) -> PreflightFinding {
    PreflightFinding {
        code: code.to_string(),
        severity: PreflightSeverity::Warning,
        component: component.to_string(),
        message: message.to_string(),
        remediation: remediation.to_string(),
        last_evidence_at,
    }
}

fn critical(
    code: &str,
    component: &str,
    message: &str,
    remediation: &str,
    last_evidence_at: Option<String>,
) -> PreflightFinding {
    PreflightFinding {
        code: code.to_string(),
        severity: PreflightSeverity::Critical,
        component: component.to_string(),
        message: message.to_string(),
        remediation: remediation.to_string(),
        last_evidence_at,
    }
}

fn harness_name(harness: Harness) -> &'static str {
    match harness {
        Harness::ClaudeCode => "claude",
        Harness::CodexCli => "codex",
        Harness::GrokBuild => "grok",
        Harness::OpenCode => "opencode",
        Harness::AntigravityCli => "agy",
    }
}

fn collect_binary_facts(
    project_root: &Path,
    probe: &impl RepositoryProbe,
    deadline: Deadline,
) -> BinaryFacts {
    let configured_raw = std::env::var("CAS_EXPECTED_DEPLOYMENT_SHA").ok();
    let configured_sha = configured_raw
        .as_deref()
        .filter(|sha| valid_sha(sha))
        .map(ToOwned::to_owned);
    let configured_sha_invalid = configured_raw.is_some() && configured_sha.is_none();
    let source_root = std::env::var_os("CAS_SOURCE_DIR")
        .map(PathBuf::from)
        .or_else(|| is_cas_source_checkout(project_root).then(|| project_root.to_path_buf()));
    let source_result = source_root
        .as_deref()
        .map(|root| probe.git_output(root, &["rev-parse", "HEAD"]));
    let source_probe_timed_out = matches!(&source_result, Some(Err(BoundedCommandError::TimedOut)));
    let source_sha = source_result
        .and_then(Result::ok)
        .filter(|sha| valid_sha(sha));
    let (running_sha, build_date) = crate::host::host().build_identity();
    let running_sha = running_sha.to_string();
    let provenance = match (&source_root, &source_sha) {
        (Some(root), Some(source))
            if configured_raw.is_none()
                && valid_sha(&running_sha)
                && !shas_compatible(source, &running_sha) =>
        {
            probe_deployment_provenance(
                root,
                source,
                &running_sha,
                cas_types::CAS_VERSION,
                probe,
                deadline,
            )
        }
        _ => DeploymentProvenance::default(),
    };
    BinaryFacts {
        running_sha,
        source_sha,
        configured_sha,
        configured_sha_invalid,
        source_probe_timed_out,
        provenance,
        build_date: build_date.to_string(),
    }
}

/// All provenance commands share collection's absolute deadline. No fetch,
/// checkout, tag mutation, external diff or textconv is permitted here.
fn probe_deployment_provenance(
    root: &Path,
    source: &str,
    running: &str,
    version: &str,
    probe: &impl RepositoryProbe,
    deadline: Deadline,
) -> DeploymentProvenance {
    let collect = || -> Result<DeploymentProvenance, BoundedCommandError> {
        let running = probe.git_output(
            root,
            &["rev-parse", "--verify", &format!("{running}^{{commit}}")],
        )?;
        let common = probe.git_output(root, &["merge-base", source, &running])?;
        if common == source {
            return Ok(DeploymentProvenance {
                relation: DeploymentRelation::Ahead,
                released: false,
            });
        }
        if common == running {
            return Ok(DeploymentProvenance {
                relation: DeploymentRelation::Behind,
                released: false,
            });
        }
        let released = match probe.git_output(
            root,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/tags/v{version}^{{commit}}"),
            ],
        ) {
            Ok(tag) => tag == running,
            Err(BoundedCommandError::TimedOut) => return Err(BoundedCommandError::TimedOut),
            Err(_) => false,
        };
        // Exclude known non-runtime documentation only. Some docs (for example
        // docs/review/pr-body.md) are embedded production inputs. Builtin skills,
        // hooks, scripts, config, manifests and unknown paths remain required.
        let output = run_command(
            Command::new("git").arg("-C").arg(root).args([
                "diff",
                "--quiet",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                &common,
                source,
                "--",
                ".",
                ":(exclude)cas-cli/docs",
                ":(exclude).claude/CODEMAP.md",
                ":(exclude).codex/CODEMAP.md",
                ":(exclude).Codex/CODEMAP.md",
                ":(exclude)README.md",
                ":(exclude)CHANGELOG.md",
            ]),
            deadline,
            GIT_PROBE_TIMEOUT,
        )?;
        let relation = match output.status.code() {
            Some(0) => DeploymentRelation::DivergedDocumentation,
            Some(1) => DeploymentRelation::DivergedRuntime,
            _ => return Err(BoundedCommandError::Io),
        };
        Ok(DeploymentProvenance { relation, released })
    };
    collect().unwrap_or_else(|error| DeploymentProvenance {
        relation: if matches!(error, BoundedCommandError::TimedOut) {
            DeploymentRelation::TimedOut
        } else {
            DeploymentRelation::Unavailable
        },
        released: false,
    })
}

fn valid_sha(value: &str) -> bool {
    (7..=40).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_cas_source_checkout(path: &Path) -> bool {
    std::fs::read_to_string(path.join("cas-cli/Cargo.toml"))
        .ok()
        .is_some_and(|manifest| manifest.lines().any(|line| line.trim() == "name = \"cas\""))
}

fn cas_mcp_is_configured(project_root: &Path) -> bool {
    let config = std::fs::read_to_string(project_root.join(".mcp.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
    let Some(config) = config else {
        return false;
    };
    let command_ok = config
        .pointer("/mcpServers/cas/command")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|command| {
            Path::new(command)
                .file_name()
                .is_some_and(|name| name == "cas")
        });
    let serve_arg = config
        .pointer("/mcpServers/cas/args")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|args| args.iter().any(|arg| arg.as_str() == Some("serve")));
    command_ok && serve_arg
}

fn collect_proxy_facts(
    cas_root: &Path,
    live: Option<ProxySnapshotInput>,
    hooks: &impl FactoryPreflightHooks,
) -> ProxyFacts {
    #[cfg(feature = "mcp-proxy")]
    {
        let proxy_path = cas_root.join("proxy.toml");
        let _ = live;
        let (configured, invalid_config) = match cmcp_core::config::Config::load_merged(
            proxy_path.exists().then_some(proxy_path.as_path()),
        ) {
            Ok(config) => (config.servers.len(), false),
            Err(_) => (0, true),
        };
        let (snapshot, evidence_failure) = match hooks.proxy_snapshot(cas_root) {
            Ok(snapshot) => (Some(snapshot), None),
            Err(ProxyEvidenceFailure::ConfigInvalid) => {
                return ProxyFacts {
                    configured,
                    invalid_config: true,
                    snapshot: None,
                    evidence_failure: Some(ProxyEvidenceFailure::Invalid),
                };
            }
            Err(failure) => (None, Some(failure)),
        };
        ProxyFacts {
            configured,
            invalid_config,
            snapshot,
            evidence_failure,
        }
    }
    #[cfg(not(feature = "mcp-proxy"))]
    {
        let _ = (cas_root, live, hooks);
        ProxyFacts {
            configured: 0,
            invalid_config: false,
            snapshot: None,
            evidence_failure: Some(ProxyEvidenceFailure::Missing),
        }
    }
}

fn required_harnesses(project_root: &Path) -> HashSet<Harness> {
    let config = std::fs::read_to_string(project_root.join(".cas/config.toml"))
        .ok()
        .and_then(|raw| toml::from_str::<crate::config::Config>(&raw).ok())
        .unwrap_or_default();
    let llm = config.llm();
    ["supervisor", "worker"]
        .into_iter()
        .filter_map(|role| harness_from_config(llm.harness_for_role(role)))
        .collect()
}

fn harness_from_config(value: &str) -> Option<Harness> {
    match value.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" => Some(Harness::ClaudeCode),
        "codex" | "codex-cli" => Some(Harness::CodexCli),
        "grok" | "grok-build" => Some(Harness::GrokBuild),
        "opencode" => Some(Harness::OpenCode),
        "agy" | "antigravity" => Some(Harness::AntigravityCli),
        _ => None,
    }
}

fn probe_default_harness_versions(deadline: Deadline) -> HashMap<Harness, VersionProbe> {
    std::thread::scope(|scope| {
        let handles = registered_harnesses()
            .into_iter()
            .map(|harness| {
                (
                    harness,
                    scope.spawn(move || probe_version(harness_program(harness), deadline)),
                )
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|(harness, handle)| (harness, handle.join().unwrap_or(VersionProbe::Unavailable)))
            .collect()
    })
}

fn harness_program(harness: Harness) -> &'static str {
    match harness {
        Harness::ClaudeCode => "claude",
        Harness::CodexCli => "codex",
        Harness::GrokBuild => "grok",
        Harness::OpenCode => "opencode",
        Harness::AntigravityCli => "agy",
    }
}

fn probe_version(program: &str, deadline: Deadline) -> VersionProbe {
    probe_command_version(program, &["--version"], deadline)
}

fn probe_command_version(program: &str, args: &[&str], deadline: Deadline) -> VersionProbe {
    match run_command(
        Command::new(program).args(args),
        deadline,
        VERSION_PROBE_TIMEOUT,
    ) {
        Ok(output) if output.status.success() => {
            parse_version(&String::from_utf8_lossy(&output.stdout))
                .map(VersionProbe::Observed)
                .unwrap_or(VersionProbe::Unavailable)
        }
        Ok(_) | Err(BoundedCommandError::Io) => VersionProbe::Unavailable,
        Err(BoundedCommandError::TimedOut) => VersionProbe::TimedOut,
    }
}

fn parse_version(output: &str) -> Option<String> {
    output
        .split_whitespace()
        .map(|token| token.trim_matches(|ch: char| !ch.is_ascii_alphanumeric() && ch != '.'))
        .find(|token| {
            token.contains('.')
                && token.chars().any(|ch| ch.is_ascii_digit())
                && token
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '-')
        })
        .map(ToOwned::to_owned)
}

/// Concise human projection of the stable report.
pub fn render_factory_preflight_human(report: &FactoryPreflightReport) -> String {
    let mut lines = vec![format!(
        "Factory preflight: {}{}",
        overall_label(report.overall),
        if report.factory_blocked {
            " (factory blocked)"
        } else {
            ""
        }
    )];
    lines.push(format!(
        "  binary: {} running={} source={}",
        state_label(report.binary.state),
        report.binary.running_deployment_sha,
        report.binary.source_sha.as_deref().unwrap_or("unavailable")
    ));
    lines.push(format!(
        "  repository: {} selector={} branch={}",
        state_label(report.repository.state),
        report
            .repository
            .selector
            .as_deref()
            .unwrap_or("unresolved"),
        report
            .repository
            .target_branch
            .as_deref()
            .unwrap_or("unresolved")
    ));
    lines.push(format!(
        "  cas mcp: {} configured={} observed={} tools={}",
        state_label(report.cas_mcp.state),
        report.cas_mcp.configured,
        report.cas_mcp.observed_via_mcp,
        report.cas_mcp.registered_tools.len()
    ));
    lines.push(format!(
        "  optional upstreams: {} healthy={} degraded={}",
        state_label(report.optional_upstreams.state),
        report.optional_upstreams.healthy,
        report.optional_upstreams.degraded
    ));
    for harness in &report.harnesses {
        lines.push(format!(
            "  {}: {} required={} capability={:?}{} observed={} expires={} validated={} live_default={} probe={} receipt_observed={} evidence={}",
            harness.harness,
            state_label(harness.state),
            harness.required,
            harness.capability,
            if harness.capability_stale { " (stale)" } else { "" },
            harness
                .capability_observed_at_ms
                .map_or_else(|| "none".to_string(), |value| value.to_string()),
            harness
                .capability_expires_at_ms
                .map_or_else(|| "none".to_string(), |value| value.to_string()),
            harness.validated_version.as_deref().unwrap_or("none"),
            harness.default_version.as_deref().unwrap_or("unavailable"),
            probe_label(harness.default_probe),
            harness
                .receipt_observed_default_version
                .as_deref()
                .unwrap_or("none"),
            harness.validated_at.as_deref().unwrap_or("none")
        ));
    }
    lines.push("Harness parity gaps:".to_string());
    for harness in cas_pty::parity::PARITY_HARNESSES {
        let gaps = cas_pty::parity::gaps(harness);
        let listed = if gaps.is_empty() {
            "none".to_string()
        } else {
            gaps.iter()
                .map(|(feature, task)| format!("{feature} ({task})"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        lines.push(format!("  {}: {listed}", harness_name(harness)));
    }
    if !report.findings.is_empty() {
        lines.push("Remediation:".to_string());
        lines.extend(report.findings.iter().map(|finding| {
            format!(
                "  - [{}] {}: {}",
                finding.code, finding.message, finding.remediation
            )
        }));
    }
    lines.join("\n")
}

fn probe_label(state: ProbeState) -> &'static str {
    match state {
        ProbeState::Observed => "observed",
        ProbeState::Unavailable => "unavailable",
        ProbeState::TimedOut => "timed_out",
    }
}

fn overall_label(overall: PreflightOverall) -> &'static str {
    match overall {
        PreflightOverall::Ready => "READY",
        PreflightOverall::Warn => "WARN",
        PreflightOverall::Critical => "CRITICAL",
    }
}

fn state_label(state: ComponentState) -> &'static str {
    match state {
        ComponentState::Ready => "ready",
        ComponentState::Stale => "stale",
        ComponentState::Degraded => "degraded",
        ComponentState::Missing => "missing",
        ComponentState::Critical => "critical",
    }
}

#[cfg(test)]
mod tests;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support;
