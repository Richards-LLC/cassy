//! Read-only hub account inventory for Commander's Accounts sheet.
//!
//! The machine's home gateway is described by its user-level
//! `[factory.gateway]` settings: readiness uses the worker probe, and the
//! upstream accounts come from the hub's existing dashboard. Neither key nor
//! address leaves this machine, and Codex Team accounts are never listed.
use crate::account_registry::{Account, QuotaReading, UsageSource, UsageWindow};
use crate::hub::{HubRuntimeHooks, UsageReading};
use cas_types::factory_gateway::FactoryGatewayConfig;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The only dashboard paths Cassy may request. Every request is a GET.
const READ_PATHS: &[&str] = &["/v0/management/auth-files", INSPECTION_RUNS];
/// The hub's latest codex-inspection runs: its timer reads each account's usage
/// through the provider's zero-cost usage endpoint. Cassy never starts a run.
const INSPECTION_RUNS: &str = "/v0/management/codex-inspection/runs?limit=5";
const INSPECTION_RUN: &str = "/v0/management/codex-inspection/runs/";

/// Allowlisted reads only: the fixed paths, or one inspection run by its numeric id.
fn is_read_path(path: &str) -> bool {
    READ_PATHS.contains(&path)
        || path.strip_prefix(INSPECTION_RUN).is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DashboardError {
    /// A path outside [`READ_PATHS`] was asked for; nothing was sent.
    NotReadOnly,
    Failed(String),
}

pub(crate) struct Dashboard {
    endpoint: String,
    key: String,
}

impl Dashboard {
    /// The single request method: GET of an allowlisted read path.
    pub(crate) fn get(&self, path: &str) -> Result<serde_json::Value, DashboardError> {
        if !is_read_path(path) {
            return Err(DashboardError::NotReadOnly);
        }
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .redirects(0)
            .build();
        agent
            .get(&format!("{}{path}", self.endpoint))
            .set("Authorization", &format!("Bearer {}", self.key))
            .call()
            .map_err(|error| match error {
                ureq::Error::Status(code, _) => DashboardError::Failed(format!("dashboard answered {code}")),
                ureq::Error::Transport(error) => DashboardError::Failed(format!("dashboard unreachable ({})", error.kind())),
            })?
            .into_json()
            .map_err(|_| DashboardError::Failed("dashboard answered with unreadable JSON".into()))
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HubAccount {
    pub provider: String,
    /// Masked as the dashboard masks it: `pip***@example.com`.
    pub label: String,
    /// Unmasked account label for local CLI display only; never sent over HTTP.
    #[serde(skip_serializing)]
    pub raw_label: String,
    /// `active`, `disabled` or `unavailable`.
    pub state: &'static str,
    pub recent_requests: u64,
    pub recent_failed: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recent_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<UsageWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_observed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_source: Option<&'static str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct GatewayInventory {
    /// `off` (gateway disabled), `ready` or `unavailable`.
    pub status: &'static str,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<&'static str>,
    /// `ok`, `off` (no dashboard configured) or `unavailable`.
    pub inventory: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inventory_reason: Option<String>,
    pub accounts: Vec<HubAccount>,
    /// Codex Team accounts present on the hub. Cassy does not use Team; they are counted, never listed.
    pub team_accounts: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_read_at: Option<DateTime<Utc>>,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct RawGatewayConfig {
    enabled: Option<bool>,
    endpoint: Option<String>,
    key_file: Option<String>,
    clients: Option<Vec<String>>,
}

fn read_project_gateway(path: &Path) -> RawGatewayConfig {
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Factory {
        gateway: RawGatewayConfig,
    }
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Document {
        factory: Factory,
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| toml::from_str::<Document>(&raw).ok())
        .map(|document| document.factory.gateway)
        .unwrap_or_default()
}

/// Effective `[factory.gateway]` settings merging user `~/.cas/config.toml`,
/// optional project `<cas_root>/config.toml`, and `CAS_FACTORY_GATEWAY`.
/// An explicit project `enabled` overrides the user setting; otherwise user
/// `enabled` applies machine-wide.
pub fn effective_gateway_settings(
    home: &Path,
    project_cas_root: Option<&Path>,
) -> FactoryGatewayConfig {
    let user = cas_mux::gateway::user_settings(home);
    let user_cas = home.join(".cas");
    let project = project_cas_root
        .filter(|root| {
            let same = *root == user_cas.as_path()
                || root
                    .canonicalize()
                    .ok()
                    .zip(user_cas.canonicalize().ok())
                    .is_some_and(|(a, b)| a == b);
            !same
        })
        .map(|root| read_project_gateway(&root.join("config.toml")))
        .unwrap_or_default();
    let configured_enabled = project.enabled.unwrap_or(user.enabled);
    let enabled = match std::env::var(cas_mux::gateway::ROUTE_ENV)
        .ok()
        .as_deref()
        .map(str::trim)
    {
        Some("gateway") => true,
        Some("direct") => false,
        _ => configured_enabled,
    };
    FactoryGatewayConfig {
        enabled,
        endpoint: project.endpoint.or(user.endpoint),
        key_file: project.key_file.or(user.key_file),
        clients: project.clients.or(user.clients),
        dashboard: user.dashboard,
        dashboard_key_file: user.dashboard_key_file,
    }
}

/// Whether machine-level Home Gateway unified mode is enabled.
pub fn machine_gateway_enabled(home: &Path) -> bool {
    effective_gateway_settings(home, None).enabled
}

pub(crate) fn inventory_with_hooks(hooks: &HubRuntimeHooks) -> GatewayInventory {
    let home = dirs::home_dir();
    let settings = home
        .as_deref()
        .map(|home| effective_gateway_settings(home, None))
        .unwrap_or_default();
    let stamp = home.as_deref().map(|home| home.join(LAST_READ));
    inventory_with(&settings, stamp.as_deref(), || Some((hooks.antigravity_usage)()))
}

/// Read Home Gateway readiness and hub account inventory (with live quota
/// windows and optional fused Antigravity headroom) for CLI callers.
pub fn inventory_for_cli(
    home: &Path,
    project_cas_root: Option<&Path>,
    antigravity: impl FnOnce() -> Option<UsageReading>,
) -> (FactoryGatewayConfig, GatewayInventory) {
    let settings = effective_gateway_settings(home, project_cas_root);
    let stamp = home.join(LAST_READ);
    let inventory = inventory_with(&settings, Some(&stamp), antigravity);
    (settings, inventory)
}

/// Routing readiness and the hub's accounts are independent: a machine with
/// only the dashboard keys (no endpoint) routes nothing, yet still lists the
/// hub's accounts read-only.
pub fn inventory_with(
    settings: &FactoryGatewayConfig,
    stamp: Option<&Path>,
    antigravity: impl FnOnce() -> Option<UsageReading>,
) -> GatewayInventory {
    let host = settings
        .endpoint
        .as_deref()
        .filter(|endpoint| !endpoint.trim().is_empty())
        .and_then(cas_mux::gateway::host_kind);
    let mut inventory = if !settings.enabled {
        GatewayInventory {
            status: "off",
            enabled: false,
            host,
            inventory: "off",
            ..Default::default()
        }
    } else {
        let readiness = cas_mux::gateway::readiness(settings);
        GatewayInventory {
            status: if readiness.is_ok() { "ready" } else { "unavailable" },
            enabled: true,
            reason: readiness.err().map(|reason| home_relative(&reason)),
            host,
            inventory: "off",
            ..Default::default()
        }
    };
    let Some(dashboard) = settings.dashboard.as_deref().filter(|url| !url.trim().is_empty()) else {
        return inventory;
    };
    let read = dashboard_client(dashboard, settings.dashboard_key_file.as_deref()).and_then(
        |client| {
            let files = client.get(READ_PATHS[0]).map_err(|error| match error {
                DashboardError::NotReadOnly => "refused a non-read dashboard path".to_string(),
                DashboardError::Failed(reason) => reason,
            })?;
            let inspection = latest_inspection(&client);
            Ok((files, inspection))
        },
    );
    match read {
        Ok((files, inspection)) => {
            if let Some(stamp) = stamp
                && let Some(parent) = stamp.parent()
                && std::fs::create_dir_all(parent).is_ok()
            {
                let _ = cas_runtime::fs_stamp::atomic_write(stamp, &Utc::now().to_rfc3339());
            }
            let (accounts, team) = project_with_quota(&files, inspection.as_ref(), antigravity);
            inventory.inventory = "ok";
            inventory.accounts = accounts;
            inventory.team_accounts = team;
        }
        Err(reason) => {
            inventory.inventory = "unavailable";
            inventory.inventory_reason = Some(home_relative(&reason));
            inventory.last_read_at = stamp
                .and_then(|path| std::fs::read_to_string(path).ok())
                .and_then(|at| at.trim().parse().ok());
        }
    }
    inventory
}

/// The quota the hub holds for each login: one number for one account on
/// every machine that reads this hub. Reading it needs only the user-level
/// dashboard keys, never the gateway endpoint, so pointing a machine's
/// Accounts here never routes its workers through the hub.
#[derive(Debug)]
pub enum SharedQuota {
    /// No dashboard configured: each machine shows its own read.
    Off,
    /// Configured but unreadable: no number is shown, only when the hub last answered.
    Unreachable { reason: String, last_read: Option<DateTime<Utc>> },
    Read(Vec<HubQuota>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct HubQuota {
    provider: String,
    /// Lowercased login email; matched server-side, never sent to Commander.
    email: String,
    /// The provider account id (Codex `id_token.chatgpt_account_id`); matched
    /// server-side against the login's own rollout identity, never rendered or logged.
    account_id: Option<String>,
    windows: Vec<UsageWindow>,
    observed_at: DateTime<Utc>,
    /// Active, non-disabled, non-unavailable, non-Team hub account eligible for pool routing.
    routable: bool,
}

/// When this machine last read the hub's quota, for an unreachable hub's age.
const LAST_READ: &str = ".cas/cache/gateway-quota-read-at";

/// The one usage reader (cas-571f): with the user-level dashboard configured,
/// every account's capacity is the hub's; otherwise each machine reads its own.
pub fn shared_quota(home: &Path) -> SharedQuota {
    let stamp = home.join(LAST_READ);
    match shared_quota_with(&cas_mux::gateway::user_settings(home)) {
        None => SharedQuota::Off,
        Some(Ok(quotas)) => {
            // Only the age of an unreachable hub depends on it; a failed write loses no number.
            if let Some(parent) = stamp.parent()
                && std::fs::create_dir_all(parent).is_ok()
            {
                let _ = cas_runtime::fs_stamp::atomic_write(&stamp, &Utc::now().to_rfc3339());
            }
            SharedQuota::Read(quotas)
        }
        Some(Err(reason)) => SharedQuota::Unreachable {
            reason,
            last_read: std::fs::read_to_string(&stamp).ok().and_then(|at| at.trim().parse().ok()),
        },
    }
}

/// Whether the user-level dashboard is configured, so the hub is the only usage source.
pub fn quota_on(home: &Path) -> bool {
    dashboard(&cas_mux::gateway::user_settings(home)).is_some()
}

fn dashboard(settings: &cas_types::factory_gateway::FactoryGatewayConfig) -> Option<&str> {
    settings.dashboard.as_deref().filter(|url| !url.trim().is_empty())
}

/// `None` when no dashboard is configured, else the hub's quotas or why they're unreadable.
fn shared_quota_with(settings: &cas_types::factory_gateway::FactoryGatewayConfig) -> Option<Result<Vec<HubQuota>, String>> {
    let dashboard = dashboard(settings)?;
    let client = match dashboard_client(dashboard, settings.dashboard_key_file.as_deref()) {
        Ok(client) => client,
        Err(reason) => return Some(Err(home_relative(&reason))),
    };
    Some(match client.get(READ_PATHS[0]) {
        // The inspection is a freshness top-up: without it, traffic signals still count.
        Ok(files) => Ok(quotas(&files, latest_inspection(&client).as_ref())),
        Err(DashboardError::NotReadOnly) => Err("refused a non-read dashboard path".into()),
        Err(DashboardError::Failed(reason)) => Err(home_relative(&reason)),
    })
}

/// The newest completed codex-inspection run, with its per-account results.
fn latest_inspection(client: &Dashboard) -> Option<serde_json::Value> {
    let runs = client.get(INSPECTION_RUNS).ok()?;
    let run = runs["items"].as_array()?.iter()
        .find(|run| run["status"] == "completed" && run["finishedAtMs"].as_i64().is_some_and(|at| at > 0))?;
    client.get(&format!("{INSPECTION_RUN}{}", run["id"].as_u64()?)).ok()
}

/// An inspection run's quota windows per auth index, with when they were read.
fn inspection_windows(run: &serde_json::Value) -> HashMap<String, (Vec<UsageWindow>, DateTime<Utc>)> {
    // CPA Manager Plus 1.14.10 run detail: {run: {id, status, finishedAtMs}, results}.
    let finished = run["run"]["finishedAtMs"].as_i64().filter(|at| *at > 0);
    let mut out = HashMap::new();
    for result in run["results"].as_array().into_iter().flatten() {
        let Some(index) = result["authIndex"].as_str().filter(|index| !index.is_empty()) else { continue };
        let Some(read) = result["createdAtMs"].as_i64().or(finished).and_then(DateTime::from_timestamp_millis) else { continue };
        let windows: Vec<UsageWindow> = result["quotaWindows"].as_array().into_iter().flatten().filter_map(|window| {
            let name = match window["limitWindowSeconds"].as_i64()? {
                18_000 => "5h",
                604_800 => "weekly",
                _ => return None,
            };
            Some(UsageWindow {
                name: name.into(),
                used_percent: window["usedPercent"].as_f64(),
                resets_at: window["resetAtMs"].as_i64().and_then(DateTime::from_timestamp_millis),
            })
        }).collect();
        if !windows.is_empty() {
            out.insert(index.to_string(), (windows, read));
        }
    }
    out
}

impl QuotaReading for SharedQuota {
    fn apply(&self, accounts: &mut [Account]) {
        SharedQuota::apply(self, accounts)
    }
}

impl SharedQuota {
    /// Off leaves each account's own read. Otherwise every number is the
    /// hub's: a login the hub doesn't hold, or an unreachable hub, shows
    /// none, never this machine's local read.
    pub fn apply(&self, accounts: &mut [Account]) {
        for account in accounts.iter_mut() {
            let source = match self {
                SharedQuota::Off => continue,
                SharedQuota::Unreachable { reason, last_read } => UsageSource::HubUnreachable { reason: reason.clone(), last_read: *last_read },
                SharedQuota::Read(quotas) => {
                    // Codex has no local email source: it matches on the account id from its own
                    // newest rollout. Providers with a login email match on that.
                    let email = account.email.as_deref().map(|email| email.trim().to_lowercase());
                    let account_id = account.identity.as_ref().and_then(|identity| identity.account_id.as_deref());
                    let matches = |quota: &&HubQuota| quota.provider == account.provider.name() && match account.provider {
                        crate::accounts::Provider::Codex => account_id.is_some() && quota.account_id.as_deref() == account_id,
                        _ => Some(&quota.email) == email.as_ref(),
                    };
                    match quotas.iter().find(matches) {
                        Some(quota) => {
                            account.windows = quota.windows.clone();
                            account.usage_observed_at = Some(quota.observed_at);
                            account.usage_source = UsageSource::Hub;
                            continue;
                        }
                        None => UsageSource::NotOnHub,
                    }
                }
            };
            account.windows.clear();
            account.usage_observed_at = None;
            account.usage_source = source;
        }
    }

    /// Live hub pool usage for a provider when a gateway-routed supervisor runs
    /// on a neutral directory with no local OAuth identity (`~/.cas/claude-base`,
    /// `~/.cas/codex-base`, or unset). Picks the active, routable hub account
    /// with the lowest peak utilization (most headroom).
    pub(crate) fn provider_reading(
        &self,
        provider: crate::accounts::Provider,
        now: DateTime<Utc>,
    ) -> (Vec<UsageWindow>, Option<DateTime<Utc>>, UsageSource) {
        match self {
            SharedQuota::Off => (Vec::new(), None, UsageSource::Local),
            SharedQuota::Unreachable { reason, last_read } => (
                Vec::new(),
                None,
                UsageSource::HubUnreachable {
                    reason: reason.clone(),
                    last_read: *last_read,
                },
            ),
            SharedQuota::Read(quotas) => {
                let best = quotas
                    .iter()
                    .filter(|quota| {
                        quota.provider == provider.name()
                            && quota.routable
                            && !quota.windows.is_empty()
                    })
                    .min_by(|left, right| {
                        peak_used_percent(left, now)
                            .total_cmp(&peak_used_percent(right, now))
                            .then_with(|| right.observed_at.cmp(&left.observed_at))
                            .then_with(|| left.email.cmp(&right.email))
                    });
                match best {
                    Some(quota) => (quota.windows.clone(), Some(quota.observed_at), UsageSource::Hub),
                    None => (Vec::new(), None, UsageSource::NotOnHub),
                }
            }
        }
    }
}

fn peak_used_percent(quota: &HubQuota, now: DateTime<Utc>) -> f64 {
    quota
        .windows
        .iter()
        .filter(|window| window.resets_at.is_none_or(|at| at > now))
        .filter_map(|window| window.used_percent)
        .fold(None, |peak: Option<f64>, used| {
            Some(peak.map_or(used, |current| current.max(used)))
        })
        .unwrap_or_else(|| {
            if quota
                .windows
                .iter()
                .any(|window| window.resets_at.is_some_and(|at| at <= now))
            {
                0.0
            } else {
                100.0
            }
        })
}

fn file_quota(
    file: &serde_json::Value,
    provider: &str,
    inspected: &HashMap<String, (Vec<UsageWindow>, DateTime<Utc>)>,
) -> Option<(Vec<UsageWindow>, DateTime<Utc>)> {
    let quota = &file["quota"];
    let traffic_at = quota["observed_at"]
        .as_str()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.with_timezone(&Utc));
    let signal = |key: &str| -> Option<f64> {
        let value = &quota["signals"][key];
        value.as_f64().or_else(|| value.as_str()?.trim().parse().ok())
    };
    let at = |key: &str| signal(key).and_then(|secs| DateTime::from_timestamp(secs as i64, 0));
    let windows: Vec<UsageWindow> = match provider {
        "claude" => [("5h", "5h"), ("7d", "weekly")]
            .into_iter()
            .filter_map(|(header, name)| {
                let used = signal(&format!("Anthropic-Ratelimit-Unified-{header}-Utilization"))?;
                Some(UsageWindow {
                    name: name.into(),
                    used_percent: Some(used * 100.0),
                    resets_at: at(&format!("Anthropic-Ratelimit-Unified-{header}-Reset")),
                })
            })
            .collect(),
        "codex" => ["Primary", "Secondary"]
            .into_iter()
            .filter_map(|which| {
                let name = match signal(&format!("X-Codex-{which}-Window-Minutes"))? as i64 {
                    300 => "5h",
                    10080 => "weekly",
                    _ => return None,
                };
                Some(UsageWindow {
                    name: name.into(),
                    used_percent: signal(&format!("X-Codex-{which}-Used-Percent")),
                    resets_at: at(&format!("X-Codex-{which}-Reset-At")),
                })
            })
            .collect(),
        _ => return None,
    };
    let traffic = traffic_at.filter(|_| !windows.is_empty()).map(|at| (windows, at));
    let inspection = file["auth_index"]
        .as_str()
        .and_then(|index| inspected.get(index))
        .cloned();
    match (traffic, inspection) {
        (Some(traffic), Some(inspection)) => {
            Some(if inspection.1 > traffic.1 { inspection } else { traffic })
        }
        (traffic, inspection) => traffic.or(inspection),
    }
}

/// Auth-file `quota.signals` → usage windows, per provider's header family,
/// replaced by the hub's inspection read of the same account when that is newer.
pub fn quotas(files: &serde_json::Value, inspection: Option<&serde_json::Value>) -> Vec<HubQuota> {
    let inspected = inspection.map(inspection_windows).unwrap_or_default();
    let mut out = Vec::new();
    for file in files["files"].as_array().into_iter().flatten() {
        let (Some(provider), Some(email)) = (file["provider"].as_str(), file["email"].as_str()) else { continue };
        let Some((windows, observed_at)) = file_quota(file, provider, &inspected) else { continue };
        let account_id = file["id_token"]["chatgpt_account_id"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let plan = file["id_token"]["plan_type"]
            .as_str()
            .or_else(|| file["plan"].as_str())
            .unwrap_or_default();
        let status = file["status"].as_str().unwrap_or_default();
        let routable = file["disabled"].as_bool() != Some(true)
            && file["unavailable"].as_bool() != Some(true)
            && !status.eq_ignore_ascii_case("disabled")
            && !status.eq_ignore_ascii_case("unavailable")
            && !status.eq_ignore_ascii_case("error")
            && !(provider == "codex" && plan.eq_ignore_ascii_case("team"));
        out.push(HubQuota {
            provider: provider.into(),
            email: email.trim().to_lowercase(),
            account_id,
            windows,
            observed_at,
            routable,
        });
    }
    out
}

fn dashboard_client(url: &str, key_file: Option<&str>) -> Result<Dashboard, String> {
    let endpoint = cas_mux::gateway::validate_endpoint(url).map_err(|_| "dashboard must be loopback or tailnet".to_string())?;
    let key_file = key_file
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(cas_pty::expand_codex_home(path)))
        .ok_or("factory.gateway.dashboard_key_file is not set")?;
    let key = cas_pty::gateway_key::read_gateway_key(&key_file)?;
    Ok(Dashboard { endpoint, key })
}

fn provider_rank(provider: &str) -> u8 {
    match provider.to_ascii_lowercase().as_str() {
        "claude" => 0,
        "codex" => 1,
        "antigravity" | "agy" => 2,
        "xai" | "grok" => 3,
        _ => 4,
    }
}

fn project_with_quota(
    files: &serde_json::Value,
    inspection: Option<&serde_json::Value>,
    antigravity: impl FnOnce() -> Option<UsageReading>,
) -> (Vec<HubAccount>, usize) {
    let inspected = inspection.map(inspection_windows).unwrap_or_default();
    let mut agy_reader = Some(antigravity);
    let mut agy_cached: Option<Option<UsageReading>> = None;
    let mut team = 0;
    let mut accounts = Vec::new();
    for file in files["files"].as_array().into_iter().flatten() {
        let text = |key: &str| file[key].as_str().unwrap_or_default().trim().to_string();
        let provider = text("provider");
        let plan = file["id_token"]["plan_type"]
            .as_str()
            .or_else(|| file["plan"].as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        if provider == "codex"
            && plan.as_deref().is_some_and(|p| p.eq_ignore_ascii_case("team"))
        {
            team += 1;
            continue;
        }
        let raw_label = [text("email"), text("label"), text("account")]
            .into_iter()
            .find(|value| !value.is_empty())
            .unwrap_or_else(|| "unnamed account".into());
        let buckets = file["recent_requests"].as_array().cloned().unwrap_or_default();
        let count = |key: &str| buckets.iter().map(|bucket| bucket[key].as_u64().unwrap_or(0)).sum::<u64>();
        let state = if file["disabled"].as_bool() == Some(true)
            || file["status"]
                .as_str()
                .is_some_and(|status| status.eq_ignore_ascii_case("disabled"))
        {
            "disabled"
        } else if file["unavailable"].as_bool() == Some(true)
            || file["status"]
                .as_str()
                .is_some_and(|status| {
                    status.eq_ignore_ascii_case("unavailable")
                        || status.eq_ignore_ascii_case("error")
                })
        {
            "unavailable"
        } else {
            "active"
        };
        let (mut windows, mut usage_observed_at, mut usage_source) =
            match file_quota(file, &provider, &inspected) {
                Some((windows, observed_at)) => (windows, Some(observed_at), Some("hub")),
                None => (Vec::new(), None, None),
            };
        if matches!(provider.as_str(), "antigravity" | "agy") && windows.is_empty() {
            let reading = agy_cached.get_or_insert_with(|| agy_reader.take().and_then(|f| f()));
            if let Some(agy) = reading.as_ref().filter(|agy| !agy.windows.is_empty()) {
                windows = agy.windows.clone();
                usage_observed_at = agy.observed_at;
                usage_source = Some("agy_usage");
            }
        }
        accounts.push(HubAccount {
            provider,
            label: mask(&raw_label),
            raw_label,
            state,
            recent_requests: count("success") + count("failed"),
            recent_failed: count("failed"),
            recent_minutes: bucket_minutes(&buckets),
            plan,
            windows,
            usage_observed_at,
            usage_source,
            reason: None,
        });
    }
    accounts.sort_by_key(|account| provider_rank(&account.provider));
    (accounts, team)
}

/// `"14:40-14:50"` buckets → the minutes they cover together.
fn bucket_minutes(buckets: &[serde_json::Value]) -> Option<u32> {
    let span = buckets.first()?["time"].as_str()?;
    let (start, end) = span.split_once('-')?;
    let minutes = |clock: &str| -> Option<i64> {
        let (hours, minutes) = clock.trim().split_once(':')?;
        Some(hours.parse::<i64>().ok()? * 60 + minutes.parse::<i64>().ok()?)
    };
    let width = (minutes(end)? - minutes(start)?).rem_euclid(24 * 60);
    u32::try_from(width * buckets.len() as i64).ok().filter(|total| *total > 0)
}

fn mask(label: &str) -> String {
    match label.split_once('@') {
        Some((local, domain)) => format!("{}***@{domain}", local.chars().take(3).collect::<String>()),
        None => label.to_string(),
    }
}

/// Readiness reasons may name the key file; keep only a home-relative form.
fn home_relative(reason: &str) -> String {
    match dirs::home_dir() {
        Some(home) => reason.replace(&home.display().to_string(), "~"),
        None => reason.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dashboard key is an admin key, so the client can only GET an
    /// allowlisted read path; anything else is refused before any request.
    #[test]
    fn dashboard_client_refuses_every_path_but_the_read_allowlist() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = Dashboard { endpoint: format!("http://{}", listener.local_addr().unwrap()), key: "k".into() };
        for path in ["/v0/management/auth-files/delete", "/v0/management/config", "/v0/management/api-keys", "/v0/management/auth-files?x=1"] {
            assert_eq!(client.get(path).unwrap_err(), DashboardError::NotReadOnly, "{path}");
        }
        assert!(listener.accept().is_err(), "a refused path must not reach the dashboard");
    }

    /// prowl's approved setup: dashboard keys, no routing endpoint. The real
    /// `/v1/accounts/gateway` body reports routing off and still lists the
    /// hub's accounts from the dashboard.
    #[test]
    fn a_dashboard_only_machine_lists_hub_accounts_with_routing_off() {
        use std::io::{Read, Write};
        use std::os::unix::fs::PermissionsExt;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dashboard = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut request = [0u8; 2048];
                let read = stream.read(&mut request).unwrap_or(0);
                let authorized = String::from_utf8_lossy(&request[..read]).contains("Bearer admin-key");
                let body = serde_json::json!({"files": [{"provider": "claude", "email": "hello@example.com", "recent_requests": []}]}).to_string();
                let status = if authorized { "200 OK" } else { "401 Unauthorized" };
                let _ = stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
            }
        });
        let temp = tempfile::tempdir().unwrap();
        let key = temp.path().join("admin.key");
        std::fs::write(&key, "admin-key\n").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let settings = cas_types::factory_gateway::FactoryGatewayConfig {
            dashboard: Some(dashboard),
            dashboard_key_file: Some(key.display().to_string()),
            ..Default::default()
        };
        let inventory = inventory_with(&settings, None, || None);
        assert_eq!((inventory.status, inventory.inventory, inventory.enabled), ("off", "ok", false));
        assert_eq!(inventory.accounts.len(), 1);
        assert!(cas_mux::gateway::readiness(&settings).is_err(), "no endpoint: this machine's workers stay direct");
    }

    /// cas-966b: with no Codex traffic for 9 h, the hub's own inspection read
    /// (its timer, zero-cost usage endpoint) refreshes the login through the
    /// real quota source; Cassy only GETs the runs and never starts one.
    #[test]
    fn a_newer_inspection_run_refreshes_a_login_with_no_traffic() {
        use std::io::{Read, Write};
        use std::os::unix::fs::PermissionsExt;
        let now = Utc::now();
        let stale = (now - chrono::Duration::hours(9)).to_rfc3339();
        let fresh_ms = (now - chrono::Duration::minutes(4)).timestamp_millis();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dashboard = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut request = [0u8; 2048];
                let read = stream.read(&mut request).unwrap_or(0);
                let line = String::from_utf8_lossy(&request[..read]).lines().next().unwrap_or_default().to_string();
                log.lock().unwrap().push(line.clone());
                let body = if line.starts_with("GET /v0/management/auth-files ") {
                    serde_json::json!({"files": [{"provider": "codex", "email": "pip@example.com", "auth_index": "fb45", "id_token": {"chatgpt_account_id": "acct-1"},
                        "quota": {"observed_at": stale, "signals": {"X-Codex-Primary-Window-Minutes": "10080", "X-Codex-Primary-Used-Percent": "88"}}}]})
                } else if line.starts_with("GET /v0/management/codex-inspection/runs?limit=5 ") {
                    serde_json::json!({"items": [{"id": 8, "status": "completed", "finishedAtMs": 0}, {"id": 7, "status": "running"}, {"id": 6, "status": "completed", "finishedAtMs": fresh_ms}]})
                } else if line.starts_with("GET /v0/management/codex-inspection/runs/6 ") {
                    serde_json::json!({"run": {"id": 6, "status": "completed", "finishedAtMs": fresh_ms}, "results": [{"authIndex": "fb45", "quotaWindows": [
                        {"limitWindowSeconds": 604800, "usedPercent": 90.0, "resetAtMs": 1795702350000i64},
                        {"limitWindowSeconds": 18000, "usedPercent": 12.0}]}]})
                } else {
                    serde_json::json!({"error": "unexpected"})
                }.to_string();
                let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
            }
        });
        let temp = tempfile::tempdir().unwrap();
        let key = temp.path().join("admin.key");
        std::fs::write(&key, "admin-key\n").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let settings = cas_types::factory_gateway::FactoryGatewayConfig {
            dashboard: Some(dashboard.clone()),
            dashboard_key_file: Some(key.display().to_string()),
            ..Default::default()
        };
        let Some(Ok(quotas)) = shared_quota_with(&settings) else { panic!("hub not read") };
        let login = &quotas[0];
        assert_eq!(login.observed_at.timestamp_millis(), fresh_ms, "the newer inspection read wins over 9 h old traffic");
        let window = |name: &str| login.windows.iter().find(|window| window.name == name).and_then(|window| window.used_percent);
        assert_eq!((window("weekly"), window("5h")), (Some(90.0), Some(12.0)));
        assert!(seen.lock().unwrap().iter().all(|line| line.starts_with("GET ")), "{:?}", seen.lock().unwrap());
        // Starting a run is the hub's timer's job: the client refuses that path outright.
        let client = Dashboard { endpoint: dashboard, key: "k".into() };
        for path in ["/v0/management/codex-inspection/run", "/v0/management/codex-inspection/runs/6/cancel"] {
            assert_eq!(client.get(path).unwrap_err(), DashboardError::NotReadOnly, "{path}");
        }
    }

    #[test]
    fn inventory_drops_codex_team_masks_labels_and_fuses_antigravity_headroom() {
        let now = Utc::now();
        let observed = "2026-12-18T14:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let files = serde_json::json!({"files": [
            {"provider": "xai", "label": "xai-main", "disabled": false, "unavailable": false},
            {"provider": "antigravity", "email": "agy@example.com", "disabled": false, "unavailable": false},
            {"provider": "claude", "email": "hello@example.com", "disabled": false, "unavailable": false,
             "quota": {"observed_at": observed.to_rfc3339(), "signals": {
                 "Anthropic-Ratelimit-Unified-5h-Utilization": "0.15",
                 "Anthropic-Ratelimit-Unified-7d-Utilization": "0.42"
             }},
             "recent_requests": [{"time": "14:40-14:50", "success": 3, "failed": 1}, {"time": "14:50-15:00", "success": 2, "failed": 0}]},
            {"provider": "codex", "email": "team@example.com", "id_token": {"plan_type": "team"}},
            {"provider": "codex", "email": "pro@example.com", "id_token": {"plan_type": "pro"}, "disabled": true},
        ]});
        let agy_windows = vec![UsageWindow {
            name: "Gemini models 5h".into(),
            used_percent: Some(20.0),
            resets_at: Some(now + chrono::Duration::hours(2)),
        }];
        let (accounts, team) = project_with_quota(&files, None, || {
            Some(UsageReading {
                observed_at: Some(observed),
                windows: agy_windows.clone(),
                rejected: false,
                note: None,
            })
        });
        assert_eq!(team, 1);
        assert_eq!(
            accounts.iter().map(|a| (a.provider.as_str(), a.label.as_str(), a.state)).collect::<Vec<_>>(),
            vec![
                ("claude", "hel***@example.com", "active"),
                ("codex", "pro***@example.com", "disabled"),
                ("antigravity", "agy***@example.com", "active"),
                ("xai", "xai-main", "active"),
            ]
        );
        assert_eq!(accounts[0].recent_requests, 6);
        assert_eq!(accounts[0].recent_failed, 1);
        assert_eq!(accounts[0].recent_minutes, Some(20));
        assert_eq!(accounts[0].usage_source, Some("hub"));
        assert_eq!(accounts[0].windows.len(), 2);
        assert_eq!(accounts[0].windows[0].used_percent.map(f64::round), Some(15.0));
        assert_eq!(accounts[0].windows[1].used_percent.map(f64::round), Some(42.0));
        assert_eq!(accounts[1].plan.as_deref(), Some("pro"));
        assert_eq!(accounts[2].usage_source, Some("agy_usage"));
        assert_eq!(accounts[2].windows, agy_windows);
        let wire = serde_json::to_string(&accounts).unwrap();
        assert!(!wire.contains("hello@example.com") && !wire.contains("raw_label"), "{wire}");
    }
}
